//! The tables an export defines, with their ordered columns and constraints, built from its DDL statements.
//!
//! Exports often run DDL out of order (a version-sorted glob reads `ref_constraints/` before `tables/`), so the
//! builder collects the statements first and applies them in two steps: every `CREATE TABLE`, then every other
//! statement in the order given. Names compare by their resolved text, so `emp`, `EMP` and `"EMP"` are one table.

use std::collections::HashMap;

use crate::dialect::Rules;
use crate::source::RunAt;
use crate::statement::{
    AlterAction, ColumnDef, ConstraintDef, ConstraintKind, ConstraintRef, ConstraintState,
    DataType, Expr, Generated, Ident, IndexColumn, Name, Statement,
};

/// Where a statement is in the input: the file's position in the run, where it runs, and its line in that file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Origin {
    pub file: usize,
    pub run: RunAt,
    pub line: u64,
}

/// Something the catalog couldn't apply, or applies differently from what the statement says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
    pub origin: Origin,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TableId(usize);

/// A table's name; `schema` is `None` for a table created without one when no default schema was given.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TableName {
    pub schema: Option<String>,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    pub name: String,
    pub data_type: DataType,
    pub default: Option<Expr<'static>>,
    pub default_on_null: bool,
    pub generated: Option<Generated>,
    /// Where an `ALTER TABLE … MODIFY` made an identity column `ALWAYS` (`true`), or `BY DEFAULT` or dropped its
    /// identity (`false`).
    pub identity_switches: Vec<(RunAt, bool)>,
    pub invisible: bool,
}

impl Column {
    /// Whether the database computes the column from the row's other columns.
    pub fn is_virtual(&self) -> bool {
        self.generated == Some(Generated::Virtual)
    }

    /// Whether the database rejects a row that runs `at` and gives the column a value other than `DEFAULT`.
    pub fn refuses_values(&self, at: RunAt) -> bool {
        match self.generated {
            Some(Generated::Virtual) => true,
            Some(Generated::Identity { always }) => self
                .identity_switches
                .iter()
                .filter(|(run, _)| *run < at)
                .max_by_key(|(run, _)| *run)
                .map_or(always, |&(_, switched)| switched),
            None => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Constraint {
    /// `None` for an unnamed one (Oracle would name it `SYS_C…`).
    pub name: Option<String>,
    pub kind: Kind,
    pub state: ConstraintState,
    /// Where it last became enabled: its declaration, or the `ENABLE` that turned it on. Rows before it are judged
    /// only when the constraint validates the rows already there.
    pub enabled_at: Origin,
}

/// A constraint, with columns as positions in the table's column list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    PrimaryKey {
        columns: Vec<usize>,
    },
    Unique {
        columns: Vec<usize>,
        /// Written by `CREATE UNIQUE INDEX`, so its name is the index's.
        index: bool,
    },
    ForeignKey {
        /// With a parent key, in that key's column order.
        columns: Vec<usize>,
        parent: Parent,
    },
    NotNull {
        column: usize,
    },
    Check {
        condition: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Parent {
    /// The parent table's primary key or unique constraint, by its position in that table's constraints, with the
    /// key's columns.
    Key {
        table: TableId,
        constraint: usize,
        columns: Vec<usize>,
    },
    /// The parent table isn't in the input, so the foreign key can't be verified; its name as written.
    Missing(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table {
    pub name: TableName,
    pub columns: Vec<Column>,
    pub constraints: Vec<Constraint>,
    pub created: Origin,
    /// An `ALTER TABLE` changed it in a way the catalog doesn't follow.
    pub unfollowed: bool,
    /// The last `ALTER TABLE` whose change the catalog also applies to the rows before it: an added column, a
    /// disabled constraint.
    pub reshaped_at: Option<RunAt>,
}

impl Table {
    /// Whether the catalog may judge a row that runs `at` by a table other than the one the row met.
    pub fn differs_for(&self, at: RunAt) -> bool {
        self.unfollowed || self.reshaped_at.is_some_and(|reshaped| at < reshaped)
    }

    fn reshape(&mut self, at: RunAt) {
        self.reshaped_at = self.reshaped_at.max(Some(at));
    }

    pub fn column(&self, name: &str) -> Option<usize> {
        self.columns.iter().position(|c| c.name == name)
    }

    /// The names of the columns at `positions`.
    pub fn column_names(&self, positions: &[usize]) -> Vec<String> {
        positions
            .iter()
            .filter_map(|&p| self.columns.get(p))
            .map(|c| c.name.clone())
            .collect()
    }

    /// Whether some constraint reads each column: a key's, a foreign key's or a NOT NULL's.
    pub fn read_columns(&self) -> Vec<bool> {
        let mut read = vec![false; self.columns.len()];
        for constraint in &self.constraints {
            let columns: &[usize] = match &constraint.kind {
                Kind::PrimaryKey { columns }
                | Kind::Unique { columns, .. }
                | Kind::ForeignKey { columns, .. } => columns,
                Kind::NotNull { column } => std::slice::from_ref(column),
                Kind::Check { .. } => &[],
            };
            for &column in columns {
                if let Some(slot) = read.get_mut(column) {
                    *slot = true;
                }
            }
        }
        read
    }

    /// The constraint that forbids NULL in the column at `position` for a row that runs `at`: a NOT NULL, else a
    /// primary key, that judges the row.
    pub fn forbids_null(&self, position: usize, at: RunAt) -> Option<&Constraint> {
        let judging = |c: &&Constraint| c.judges(at);
        let not_null = self
            .constraints
            .iter()
            .filter(judging)
            .find(|c| matches!(c.kind, Kind::NotNull { column } if column == position));
        not_null.or_else(|| {
            self.constraints.iter().filter(judging).find(
                |c| matches!(&c.kind, Kind::PrimaryKey { columns } if columns.contains(&position)),
            )
        })
    }
}

impl Constraint {
    /// Whether the constraint judges a row that runs `at`: enabled, and either enabled before the row ran or
    /// validating the rows that were there when it was enabled.
    pub fn judges(&self, at: RunAt) -> bool {
        self.state.enabled && (at > self.enabled_at.run || self.state.validated)
    }
}

/// How a name in a statement resolves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lookup {
    Found(TableId),
    Missing,
    /// Unqualified, no default schema, and tables of that name in several schemas: never guessed.
    Ambiguous(Vec<TableId>),
}

#[derive(Debug, Clone)]
pub struct Catalog {
    rules: &'static Rules,
    default_schema: Option<String>,
    /// By file position, the schema an unqualified name in the file means first: its folder's.
    homes: Vec<Option<String>>,
    tables: Vec<Table>,
    by_name: HashMap<String, Vec<TableId>>,
    /// Every foreign key written between two tables the inputs define, as (parent, child), also one whose parent key
    /// doesn't resolve.
    links: Vec<(TableId, TableId)>,
}

impl Catalog {
    /// See [`Catalog::links`].
    pub fn links(&self) -> &[(TableId, TableId)] {
        &self.links
    }

    pub fn ids(&self) -> impl Iterator<Item = TableId> {
        (0..self.tables.len()).map(TableId)
    }

    pub fn tables(&self) -> &[Table] {
        &self.tables
    }

    /// Whether an enabled constraint is checked only at commit, so a commit before the rows it needs rolls back.
    pub fn defers_checks(&self) -> bool {
        self.tables
            .iter()
            .flat_map(|t| &t.constraints)
            .any(|c| c.state.enabled && c.state.initially_deferred)
    }

    pub fn table(&self, id: TableId) -> Option<&Table> {
        self.tables.get(id.0)
    }

    /// The schema an unqualified name in the file at `file` means: the default schema, else the file's folder's.
    fn home(&self, file: usize) -> Option<&str> {
        self.default_schema
            .as_deref()
            .or_else(|| self.homes.get(file).and_then(Option::as_deref))
    }

    /// The table `name` means in the file at `file`. A qualified name matches its schema only, and an unqualified
    /// one the default schema when one is given. Else an unqualified name matches its file's folder's schema first,
    /// then a table of that name in any schema.
    pub fn resolve(&self, name: &Name<'_>, file: usize) -> Lookup {
        let candidates = self
            .by_name
            .get(&*name.name.value)
            .map_or(&[][..], Vec::as_slice);
        let given = name.schema.as_ref().map(|s| &*s.value);
        if let Some(schema) = given.or(self.default_schema.as_deref()) {
            return one_of(self.in_schema(candidates, schema));
        }
        if let Some(id) = self
            .home(file)
            .and_then(|home| self.in_schema(candidates, home).next())
        {
            return Lookup::Found(id);
        }
        one_of(candidates.iter().copied())
    }

    fn in_schema<'c>(
        &'c self,
        candidates: &'c [TableId],
        schema: &'c str,
    ) -> impl Iterator<Item = TableId> + 'c {
        candidates.iter().copied().filter(move |&id| {
            self.table(id).and_then(|t| t.name.schema.as_deref()) == Some(schema)
        })
    }

    /// A table's name as the dialect displays it.
    pub fn display(&self, name: &TableName) -> String {
        display(self.rules, name)
    }

    /// A name from a statement as the dialect displays it; unqualified, in the schema it means first in the file at
    /// `file`, when one is given.
    pub fn display_name(&self, name: &Name<'_>, file: Option<usize>) -> String {
        display(
            self.rules,
            &TableName {
                schema: name
                    .schema
                    .as_ref()
                    .map(|s| s.value.to_string())
                    .or_else(|| file.and_then(|f| self.home(f)).map(str::to_owned)),
                name: name.name.value.to_string(),
            },
        )
    }

    fn add_table(&mut self, table: Table) {
        let id = TableId(self.tables.len());
        self.by_name
            .entry(table.name.name.clone())
            .or_default()
            .push(id);
        self.tables.push(table);
    }
}

/// One of several tables, matched or found, as a lookup.
fn one_of(mut found: impl Iterator<Item = TableId>) -> Lookup {
    match (found.next(), found.next()) {
        (None, _) => Lookup::Missing,
        (Some(id), None) => Lookup::Found(id),
        (Some(first), Some(second)) => {
            Lookup::Ambiguous([first, second].into_iter().chain(found).collect())
        }
    }
}

/// A table that two `CREATE TABLE`s define: which, and where each is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedTwice {
    pub table: String,
    pub first: Origin,
    pub again: Origin,
}

/// Collects DDL statements in input order; `finish` builds the catalog from them.
#[derive(Debug)]
pub struct CatalogBuilder {
    rules: &'static Rules,
    default_schema: Option<String>,
    homes: Vec<Option<String>>,
    statements: Vec<(Statement<'static>, Origin)>,
}

impl CatalogBuilder {
    /// `default_schema` as the dialect stores it (already folded), and by file position the schema an unqualified
    /// name in the file means first.
    pub fn new(
        rules: &'static Rules,
        default_schema: Option<String>,
        homes: Vec<Option<String>>,
    ) -> Self {
        Self {
            rules,
            default_schema,
            homes,
            statements: Vec::new(),
        }
    }

    /// Keeps a DDL statement; inserts and skipped statements aren't the catalog's.
    pub fn add(&mut self, statement: Statement<'static>, origin: Origin) {
        if matches!(
            statement,
            Statement::CreateTable { .. }
                | Statement::AlterTable { .. }
                | Statement::CreateIndex { .. }
        ) {
            self.statements.push((statement, origin));
        }
    }

    /// The catalog, and what it couldn't follow; a table created twice leaves no catalog to check against.
    pub fn finish(self) -> Result<(Catalog, Vec<Issue>), CreatedTwice> {
        let mut build = Build {
            catalog: Catalog {
                rules: self.rules,
                default_schema: self.default_schema,
                homes: self.homes,
                tables: Vec::new(),
                by_name: HashMap::new(),
                links: Vec::new(),
            },
            drafts: Vec::new(),
            issues: Vec::new(),
        };
        let (creates, changes): (Vec<_>, Vec<_>) = self
            .statements
            .into_iter()
            .partition(|(s, _)| matches!(s, Statement::CreateTable { .. }));
        for (statement, origin) in creates {
            if let Statement::CreateTable {
                name,
                columns,
                constraints,
            } = statement
            {
                build.create(&name, columns, constraints, origin)?;
            }
        }
        for (statement, origin) in changes {
            match statement {
                Statement::AlterTable { table, actions } => build.alter(&table, actions, origin),
                Statement::CreateIndex {
                    name,
                    table,
                    unique: true,
                    columns,
                } => build.unique_index(&name, &table, columns, origin),
                _ => {}
            }
        }
        build.resolve();
        build.issues.sort_by_key(|i| i.origin);
        Ok((build.catalog, build.issues))
    }
}

/// A table's constraints and unique indexes as written, columns still by name, until every table is known.
#[derive(Default)]
struct Draft {
    constraints: Vec<Written>,
    indexes: Vec<(String, Vec<Ident<'static>>, Origin)>,
}

impl Draft {
    /// The latest constraint written that `target` names.
    fn find(&mut self, target: &ConstraintRef) -> Option<&mut Written> {
        let position = self.position(target)?;
        self.constraints.get_mut(position)
    }

    /// Where the latest constraint written that `target` names is.
    fn position(&self, target: &ConstraintRef) -> Option<usize> {
        let same = |a: &[Ident<'_>], b: &[Ident<'_>]| {
            a.iter().map(|i| &i.value).eq(b.iter().map(|i| &i.value))
        };
        self.constraints
            .iter()
            .rposition(|d| match (target, &d.def.kind) {
                (ConstraintRef::Named(name), _) => {
                    d.def.name.as_ref().is_some_and(|n| n.value == name.value)
                }
                (ConstraintRef::PrimaryKey, ConstraintKind::PrimaryKey { .. }) => true,
                (ConstraintRef::Unique(columns), ConstraintKind::Unique { columns: own }) => {
                    same(columns, own)
                }
                _ => false,
            })
    }
}

/// Applies one action of an `ALTER TABLE` to `table`; returns the issue when the catalog doesn't follow it.
fn apply_alter(
    rules: &Rules,
    table: &mut Table,
    draft: &mut Draft,
    action: AlterAction,
    origin: Origin,
    issues: &mut Vec<Issue>,
) -> Option<String> {
    let shown = display(rules, &table.name);
    match action {
        AlterAction::AddConstraint(constraint) => {
            draft.constraints.push(Written::new(constraint, origin));
            None
        }
        AlterAction::AddColumns(columns) => {
            add_columns(rules, table, draft, columns, origin, issues);
            table.reshape(origin.run);
            None
        }
        AlterAction::ModifyColumns(items) => {
            let written = items.into_iter().flat_map(|(_, constraints)| constraints);
            draft
                .constraints
                .extend(written.map(|c| Written::new(c, origin)));
            None
        }
        AlterAction::Identity {
            column,
            always,
            on_null,
        } => {
            let followed = match (identity_column(table, &column), always) {
                (Some(found), Some(always)) => {
                    found.identity_switches.push((origin.run, always));
                    found.default_on_null == on_null
                }
                (Some(_), None) => true,
                (None, _) => false,
            };
            (!followed).then(|| {
                format!(
                    "ALTER TABLE {shown} MODIFY {} changes its identity: not followed",
                    column.value
                )
            })
        }
        AlterAction::DropIdentity(column) => match identity_column(table, &column) {
            Some(found) => {
                found.identity_switches.push((origin.run, false));
                None
            }
            None => Some(format!(
                "ALTER TABLE {shown} MODIFY {} DROP IDENTITY, which isn't an identity column: not followed",
                column.value
            )),
        },
        AlterAction::ChangeConstraint { target, change } => match draft.find(&target) {
            Some(declared) => {
                if change.enabled == Some(true) && !declared.def.state.enabled {
                    declared.enabled_at = origin;
                }
                if change.enabled == Some(false) {
                    disable(declared, table, origin);
                }
                declared.def.state.apply(change);
                None
            }
            None => Some(format!(
                "constraint {} of {shown} is changed, but no statement adds it",
                target_text(&target)
            )),
        },
        AlterAction::DropConstraint(target) => match draft.position(&target) {
            Some(position) => {
                let dropped = draft.constraints.remove(position);
                if dropped.def.state.enabled {
                    table.reshape(origin.run);
                }
                None
            }
            None => Some(format!(
                "constraint {} of {shown} is dropped, but no statement adds it",
                target_text(&target)
            )),
        },
        AlterAction::Nullable(column) => {
            let not_null = |d: &Written| matches!(&d.def.kind, ConstraintKind::NotNull { column: c } if c.value == column.value);
            if draft
                .constraints
                .iter()
                .any(|d| d.def.state.enabled && not_null(d))
            {
                table.reshape(origin.run);
            }
            draft.constraints.retain(|d| !not_null(d));
            None
        }
        AlterAction::Other(text) => Some(format!("ALTER TABLE {shown} {text}: not followed")),
    }
}

/// The identity column of `table` named `column`.
fn identity_column<'t>(table: &'t mut Table, column: &Ident<'_>) -> Option<&'t mut Column> {
    let position = table.column(&column.value)?;
    table
        .columns
        .get_mut(position)
        .filter(|c| matches!(c.generated, Some(Generated::Identity { .. })))
}

/// Disables a constraint. The catalog then holds it disabled for the rows it judged before, too.
fn disable(declared: &mut Written, table: &mut Table, origin: Origin) {
    if declared.def.state.enabled {
        table.reshape(origin.run);
    }
    declared.def.state.enabled = false;
}

/// A constraint reference as an `ALTER TABLE` writes it.
fn target_text(target: &ConstraintRef) -> String {
    match target {
        ConstraintRef::Named(name) => name.value.to_string(),
        ConstraintRef::PrimaryKey => "PRIMARY KEY".to_owned(),
        ConstraintRef::Unique(columns) => {
            let names: Vec<&str> = columns.iter().map(|c| &*c.value).collect();
            format!("UNIQUE ({})", names.join(", "))
        }
    }
}

/// A constraint as written, with where it was declared and where it last became enabled.
struct Written {
    def: ConstraintDef,
    declared: Origin,
    enabled_at: Origin,
}

impl Written {
    fn new(def: ConstraintDef, origin: Origin) -> Self {
        Self {
            def,
            declared: origin,
            enabled_at: origin,
        }
    }
}

struct Build {
    catalog: Catalog,
    /// One per table, at the table's position.
    drafts: Vec<Draft>,
    issues: Vec<Issue>,
}

pub(crate) fn display(rules: &Rules, name: &TableName) -> String {
    match &name.schema {
        Some(schema) => rules.qualified(schema, &name.name),
        None => rules.display_ident(&name.name).into_owned(),
    }
}

fn display_name(rules: &Rules, name: &Name<'_>) -> String {
    display(
        rules,
        &TableName {
            schema: name.schema.as_ref().map(|s| s.value.to_string()),
            name: name.name.value.to_string(),
        },
    )
}

fn label(def: &ConstraintDef) -> String {
    def.name.as_ref().map_or_else(
        || "an unnamed constraint".to_owned(),
        |n| format!("constraint {}", n.value),
    )
}

fn same_columns(a: &[usize], b: &[usize]) -> bool {
    let sorted = |c: &[usize]| {
        let mut c = c.to_vec();
        c.sort_unstable();
        c
    };
    sorted(a) == sorted(b)
}

/// The columns of a key a foreign key can reference: a primary key, or a unique constraint (not a unique index).
fn referable(kind: &Kind) -> Option<(&[usize], bool)> {
    match kind {
        Kind::PrimaryKey { columns } => Some((columns, true)),
        Kind::Unique {
            columns,
            index: false,
        } => Some((columns, false)),
        _ => None,
    }
}

fn add_columns(
    rules: &Rules,
    table: &mut Table,
    draft: &mut Draft,
    columns: Vec<ColumnDef>,
    origin: Origin,
    issues: &mut Vec<Issue>,
) {
    for column in columns {
        if table.column(&column.name.value).is_some() {
            issues.push(Issue {
                origin,
                message: format!(
                    "column {} of {} is defined twice; the first is kept",
                    column.name.value,
                    display(rules, &table.name)
                ),
            });
            continue;
        }
        draft.constraints.extend(
            column
                .constraints
                .into_iter()
                .map(|c| Written::new(c, origin)),
        );
        table.columns.push(Column {
            name: column.name.value.into_owned(),
            data_type: column.data_type,
            default: column.default,
            default_on_null: column.default_on_null,
            generated: column.generated,
            identity_switches: Vec::new(),
            invisible: column.invisible,
        });
    }
}

/// The key of `parent` that `child` references, with the child's columns put in that key's order.
fn parent_key(
    rules: &Rules,
    id: TableId,
    parent: &Table,
    names: Option<&[Ident<'_>]>,
    child: &[usize],
) -> Result<Kind, String> {
    let shown = display(rules, &parent.name);
    let referenced = match names {
        None => None,
        Some(names) => Some(
            names
                .iter()
                .map(|n| {
                    parent.column(&n.value).ok_or_else(|| {
                        format!(
                            "references column {} of {shown}, which the table doesn't have",
                            n.value
                        )
                    })
                })
                .collect::<Result<Vec<_>, _>>()?,
        ),
    };
    let key = parent
        .constraints
        .iter()
        .enumerate()
        .find_map(|(position, c)| {
            let (columns, primary) = referable(&c.kind)?;
            let fits = match &referenced {
                None => primary,
                Some(r) => same_columns(columns, r),
            };
            fits.then_some((position, columns))
        });
    let Some((position, key_columns)) = key else {
        let wanted = if referenced.is_some() {
            "primary key or unique constraint on those columns"
        } else {
            "primary key"
        };
        return Err(format!("references {shown}, which has no {wanted}"));
    };
    let referenced = referenced.unwrap_or_else(|| key_columns.to_vec());
    if referenced.len() != child.len() {
        return Err(format!(
            "has {} columns but the key it references in {shown} has {}",
            child.len(),
            referenced.len()
        ));
    }
    let columns = key_columns
        .iter()
        .map(|k| {
            referenced
                .iter()
                .position(|r| r == k)
                .and_then(|i| child.get(i).copied())
        })
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| format!("doesn't match the key it references in {shown}"))?;
    Ok(Kind::ForeignKey {
        columns,
        parent: Parent::Key {
            table: id,
            constraint: position,
            columns: key_columns.to_vec(),
        },
    })
}

impl Build {
    fn issue(&mut self, origin: Origin, message: String) {
        self.issues.push(Issue { origin, message });
    }

    fn create(
        &mut self,
        name: &Name<'_>,
        columns: Vec<ColumnDef>,
        constraints: Vec<ConstraintDef>,
        origin: Origin,
    ) -> Result<(), CreatedTwice> {
        let rules = self.catalog.rules;
        let table_name = TableName {
            schema: name
                .schema
                .as_ref()
                .map(|s| s.value.to_string())
                .or_else(|| self.catalog.home(origin.file).map(str::to_owned)),
            name: name.name.value.to_string(),
        };
        if let Some(first) = self.catalog.tables.iter().find(|t| t.name == table_name) {
            return Err(CreatedTwice {
                table: display(rules, &table_name),
                first: first.created,
                again: origin,
            });
        }
        let mut draft = Draft::default();
        let mut table = Table {
            name: table_name,
            columns: Vec::new(),
            constraints: Vec::new(),
            created: origin,
            unfollowed: false,
            reshaped_at: None,
        };
        add_columns(
            rules,
            &mut table,
            &mut draft,
            columns,
            origin,
            &mut self.issues,
        );
        draft
            .constraints
            .extend(constraints.into_iter().map(|c| Written::new(c, origin)));
        self.catalog.add_table(table);
        self.drafts.push(draft);
        Ok(())
    }

    /// The position of the table a statement changes, or an issue saying why there is none.
    fn target(&mut self, name: &Name<'_>, origin: Origin, what: &str) -> Option<usize> {
        let shown = display_name(self.catalog.rules, name);
        match self.catalog.resolve(name, origin.file) {
            Lookup::Found(id) => return Some(id.0),
            Lookup::Missing => self.issue(
                origin,
                format!("{what} names table {shown}, which no CREATE TABLE in the input defines"),
            ),
            Lookup::Ambiguous(ids) => {
                let schemas = self.schemas(&ids);
                self.issue(
                    origin,
                    format!(
                        "{what} names table {shown}, which exists in several schemas ({schemas}); give a default schema"
                    ),
                );
            }
        }
        None
    }

    fn schemas(&self, ids: &[TableId]) -> String {
        let rules = self.catalog.rules;
        ids.iter()
            .filter_map(|&id| self.catalog.table(id))
            .map(|t| {
                t.name.schema.as_deref().map_or_else(
                    || "no schema".to_owned(),
                    |s| rules.display_ident(s).into_owned(),
                )
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn alter(&mut self, name: &Name<'_>, actions: Vec<AlterAction>, origin: Origin) {
        let Some(index) = self.target(name, origin, "ALTER TABLE") else {
            return;
        };
        let Self {
            catalog,
            drafts,
            issues,
        } = self;
        let rules = catalog.rules;
        let (Some(table), Some(draft)) = (catalog.tables.get_mut(index), drafts.get_mut(index))
        else {
            return;
        };
        for action in actions {
            if let Some(message) = apply_alter(rules, table, draft, action, origin, issues) {
                table.unfollowed = true;
                issues.push(Issue { origin, message });
            }
        }
    }

    fn unique_index(
        &mut self,
        name: &Name<'_>,
        table: &Name<'_>,
        columns: Vec<IndexColumn>,
        origin: Origin,
    ) {
        let Some(index) = self.target(table, origin, "CREATE UNIQUE INDEX") else {
            return;
        };
        let mut plain = Vec::new();
        for column in columns {
            match column {
                IndexColumn::Column(c) => plain.push(c),
                IndexColumn::Expression(_) => {
                    self.issue(
                        origin,
                        format!(
                            "unique index {} has an expression, so it is not checked",
                            name.name.value
                        ),
                    );
                    return;
                }
            }
        }
        if let Some(draft) = self.drafts.get_mut(index) {
            draft
                .indexes
                .push((name.name.value.to_string(), plain, origin));
        }
    }

    /// Columns to positions, unique indexes to keys, then foreign keys to their parents' keys.
    fn resolve(&mut self) {
        let drafts = std::mem::take(&mut self.drafts);
        let mut foreign = Vec::new();
        for (index, draft) in drafts.into_iter().enumerate() {
            for declared in draft.constraints {
                if matches!(declared.def.kind, ConstraintKind::ForeignKey { .. }) {
                    foreign.push((index, declared));
                } else if let Some(constraint) = self.local(index, declared) {
                    self.push_constraint(index, constraint);
                }
            }
            for (name, columns, origin) in draft.indexes {
                let label = format!("unique index {name}");
                let Some(columns) = self.positions(index, &columns, origin, &label) else {
                    continue;
                };
                if !self.covered_by_key(index, &columns) {
                    self.push_constraint(
                        index,
                        Constraint {
                            name: Some(name),
                            kind: Kind::Unique {
                                columns,
                                index: true,
                            },
                            state: ConstraintState::default(),
                            enabled_at: origin,
                        },
                    );
                }
            }
        }
        for (index, declared) in foreign {
            if let Some(constraint) = self.foreign_key(index, declared) {
                self.push_constraint(index, constraint);
            }
        }
    }

    fn push_constraint(&mut self, index: usize, constraint: Constraint) {
        if let Some(table) = self.catalog.tables.get_mut(index) {
            table.constraints.push(constraint);
        }
    }

    /// A primary key or unique constraint on the same columns that judges every row already makes an index's key
    /// unique; one added with NOVALIDATE doesn't judge the rows the index did.
    fn covered_by_key(&self, index: usize, columns: &[usize]) -> bool {
        self.catalog.tables.get(index).is_some_and(|t| {
            t.constraints.iter().any(|c| {
                c.state.enabled
                    && c.state.validated
                    && referable(&c.kind).is_some_and(|(key, _)| same_columns(key, columns))
            })
        })
    }

    /// A constraint of one table, its columns resolved; `None` with an issue when one is missing.
    fn local(&mut self, index: usize, written: Written) -> Option<Constraint> {
        let Written {
            def,
            declared: origin,
            enabled_at,
        } = written;
        let label = label(&def);
        let kind = match def.kind {
            ConstraintKind::PrimaryKey { columns } => Kind::PrimaryKey {
                columns: self.positions(index, &columns, origin, &label)?,
            },
            ConstraintKind::Unique { columns } => Kind::Unique {
                columns: self.positions(index, &columns, origin, &label)?,
                index: false,
            },
            ConstraintKind::NotNull { column } => Kind::NotNull {
                column: *self.positions(index, &[column], origin, &label)?.first()?,
            },
            ConstraintKind::Check { condition } => Kind::Check { condition },
            ConstraintKind::ForeignKey { .. } => return None,
        };
        Some(Constraint {
            name: def.name.map(|n| n.value.into_owned()),
            kind,
            state: def.state,
            enabled_at,
        })
    }

    fn positions(
        &mut self,
        index: usize,
        columns: &[Ident<'_>],
        origin: Origin,
        label: &str,
    ) -> Option<Vec<usize>> {
        let table = self.catalog.tables.get(index)?;
        let missing = columns.iter().find(|c| table.column(&c.value).is_none());
        if let Some(column) = missing {
            let message = format!(
                "{label} names column {} of {}, which the table doesn't have",
                column.value,
                display(self.catalog.rules, &table.name)
            );
            self.issue(origin, message);
            return None;
        }
        columns.iter().map(|c| table.column(&c.value)).collect()
    }

    fn foreign_key(&mut self, index: usize, written: Written) -> Option<Constraint> {
        let Written {
            def,
            declared: origin,
            enabled_at,
        } = written;
        let label = label(&def);
        let ConstraintKind::ForeignKey {
            columns,
            parent,
            parent_columns,
        } = def.kind
        else {
            return None;
        };
        let child = self.positions(index, &columns, origin, &label)?;
        let rules = self.catalog.rules;
        let kind = match self.catalog.resolve(&parent, origin.file) {
            Lookup::Found(id) => {
                self.catalog.links.push((id, TableId(index)));
                let table = self.catalog.table(id)?;
                match parent_key(rules, id, table, parent_columns.as_deref(), &child) {
                    Ok(kind) => kind,
                    Err(message) => {
                        self.issue(origin, format!("{label} {message}"));
                        return None;
                    }
                }
            }
            Lookup::Missing => Kind::ForeignKey {
                columns: child,
                parent: Parent::Missing(display_name(rules, &parent)),
            },
            Lookup::Ambiguous(ids) => {
                let schemas = self.schemas(&ids);
                let shown = display_name(rules, &parent);
                self.issue(
                    origin,
                    format!(
                        "{label} references {shown}, which exists in several schemas ({schemas}); give a default schema"
                    ),
                );
                return None;
            }
        };
        Some(Constraint {
            name: def.name.map(|n| n.value.into_owned()),
            kind,
            state: def.state,
            enabled_at,
        })
    }
}
