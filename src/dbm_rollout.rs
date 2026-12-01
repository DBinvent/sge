// Copyright (c) 2024 Vladimir Krinitsyn (DBinvent.com)
//! [rollout] A schema rollout across nodes ([rollout.md](https://github.com/dbinvent/sge/blob/main/rollout.md)):
//! what a migration changes, as diff-doc-rs's patch of the schema snapshot before it and the one
//! after, marked with the versions the two were taken at, and whether the change is backward
//! compatible - a node not yet migrated keeps working beside one that is.
//!
//! A snapshot in YAML starts with its mark, a comment - a schema file has no key for it:
//! `# sge-mark: {"version":"1.4.0","tag":"v1.4"}` - the database's last V version and the tag
//! its R scripts ran with ([Mark]). [diff] reads two snapshots into one document each, by name -
//! schema, table, column - and gives the [Rollout]: the marks, the verdict, the columns added
//! to tables there before, and the patch (the snapshot before and the patch make the one
//! after). [Rollout::parse] reads one back: a CI's, tested on a staging database, or a kept one.
//!
//! The verdict compares the two documents table by table, column by column (the patch is the
//! record). Compatible: a schema, table or index added, a column added that is nullable or has
//! a default, a type widened, NOT NULL dropped, a default changed, a foreign key or an index
//! dropped. Not: a schema, table or column dropped (a rename is a drop and an add), a column
//! added NOT NULL without a default, NOT NULL set, a type changed otherwise, a primary key
//! changed, a foreign key added to a column there before, a unique index added on columns
//! there before or made unique. What a snapshot does not hold is not judged: CHECK
//! constraints, functions, views' queries, triggers, an index's expression and WHERE.

use std::collections::{BTreeMap, BTreeSet};

use diff_doc::generic::{from_json, GenericValue};
use diff_doc::MismatchDoc;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// [rollout] the comment a YAML snapshot's mark is on
pub const MARK: &str = "# sge-mark: ";

/// [rollout] What a snapshot was taken at: the database's last V version applied, and the tag
/// its R scripts last ran with (`script_tag`, else the git revision) - from sge's history
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mark {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub version: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tag: String,
}

impl Mark {
    /// the comment line a YAML snapshot starts with; none for an empty mark
    pub fn line(&self) -> String {
        if self == &Mark::default() {
            return String::new();
        }
        format!("{}{}\n", MARK, serde_json::to_string(self).unwrap_or_default())
    }

    /// a snapshot's mark: its comment among the comments it starts with
    pub fn of(snapshot: &str) -> Option<Mark> {
        snapshot.lines()
            .take_while(|l| l.starts_with('#') || l.trim().is_empty())
            .find_map(|l| l.strip_prefix(MARK))
            .and_then(|j| serde_json::from_str(j.trim()).ok())
    }
}

/// [rollout] A column the migration adds to a table there before: a node not yet migrated
/// drops it from a write while the roll is open - when the row holds its default or NULL
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Added {
    pub schema: String,
    pub table: String,
    pub column: String,
    /// its DEFAULT, as the database says it (`'x'::text`, `now()`); none is NULL
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    pub nullable: bool,
}

/// [rollout] What a migration changes: the diff file
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Rollout {
    /// the mark of the snapshot before
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<Mark>,
    /// the mark of the snapshot after: the version the migration brings
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<Mark>,
    /// no line in `incompatible`
    pub compatible: bool,
    /// what is not backward compatible, a line each, in sge's language
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub incompatible: Vec<String>,
    /// the columns added to tables there before
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub added: Vec<Added>,
    /// diff-doc-rs's patch of the snapshot before, by name, to the one after: hunks of a
    /// path (`p`: `{n: name}` each step) and what is done there (`v`); empty when they are
    /// the same
    #[serde(default)]
    pub patch: Value,
}

impl Rollout {
    /// the diff file, in YAML
    pub fn to_yaml(&self) -> Result<String, String> {
        serde_saphyr::to_string(self).map_err(|e| tr!("rollout.write", err = e))
    }

    /// a diff file read back
    pub fn parse(text: &str) -> Result<Rollout, String> {
        let r: Rollout = serde_saphyr::from_str(text).map_err(|e| tr!("rollout.read", err = e))?;
        if r.compatible != r.incompatible.is_empty() {
            return Err(tr!("rollout.verdict"));
        }
        Ok(r)
    }

    /// whether nothing changed
    pub fn is_empty(&self) -> bool {
        self.patch.as_array().is_none_or(|a| a.is_empty())
    }

    fn no(&mut self, line: String) {
        self.incompatible.push(line);
    }
}

/// [rollout] Two snapshots in YAML - the database before a migration and after it - as the
/// diff file: their marks, the verdict, the columns added, the patch
pub fn diff(before: &str, after: &str) -> Result<Rollout, String> {
    let (b, a) = (keyed(before, "before")?, keyed(after, "after")?);
    let generic = |v: &Value, which: &str| from_json(&v.to_string())
        .map_err(|e| tr!("rollout.snapshot", which = which, err = e));
    let m = <diff_doc::diff::Mismatch as MismatchDoc<GenericValue>>::new(&generic(&b, "before")?, &generic(&a, "after")?)
        .map_err(|e| tr!("rollout.diff", err = e))?;
    let mut patch = serde_json::to_value(&m).map_err(|e| tr!("rollout.diff", err = e))?;
    if let Value::Array(hunks) = &mut patch {
        hunks.sort_by(by_path);
    }
    let mut r = Rollout { from: Mark::of(before), to: Mark::of(after), patch, ..Default::default() };
    judge(&b, &a, &mut r);
    r.compatible = r.incompatible.is_empty();
    Ok(r)
}

/// hunks by their path's parent, then by name among one map's: the same file each time - a
/// HashMap's order is not - while an array's hunks keep the order they apply in
fn by_path(x: &Value, y: &Value) -> std::cmp::Ordering {
    let (px, py) = (x["p"].as_array(), y["p"].as_array());
    let parent = |p: Option<&Vec<Value>>| p.map(|p| Value::Array(p[..p.len().saturating_sub(1)].to_vec()).to_string());
    let last = |p: Option<&Vec<Value>>| p.and_then(|p| p.last()).and_then(|l| l["n"].as_str()).map(str::to_string);
    parent(px).cmp(&parent(py)).then_with(|| match (last(px), last(py)) {
        (Some(a), Some(b)) => a.cmp(&b),
        _ => std::cmp::Ordering::Equal,
    })
}

/// A snapshot as one document by name: schema -> its keys, `tables` -> table -> its keys,
/// `columns` -> column -> its keys; a number as its text (diff-doc-rs's own way)
fn keyed(snapshot: &str, which: &str) -> Result<Value, String> {
    let doc: Value = serde_saphyr::from_str(snapshot).map_err(|e| tr!("rollout.snapshot", which = which, err = e))?;
    let not_one = || tr!("rollout.not_snapshot", which = which);
    let mut schemas = Map::new();
    for s in doc.get("database").and_then(Value::as_array).ok_or_else(not_one)? {
        let name = s.get("schemaName").and_then(Value::as_str).ok_or_else(not_one)?;
        let mut tables = Map::new();
        for t in s.get("tables").and_then(Value::as_array).into_iter().flatten() {
            let t = t.get("table").unwrap_or(t);
            let tname = t.get("tableName").and_then(Value::as_str).ok_or_else(not_one)?;
            let mut columns = Map::new();
            for c in t.get("columns").and_then(Value::as_array).into_iter().flatten() {
                let c = c.get("column").unwrap_or(c);
                let cname = c.get("name").and_then(Value::as_str).ok_or_else(not_one)?;
                columns.insert(cname.to_string(), without(c, &["name"]));
            }
            let mut table = without(t, &["tableName", "columns"]);
            table.as_object_mut().ok_or_else(not_one)?.insert("columns".to_string(), Value::Object(columns));
            tables.insert(tname.to_string(), table);
        }
        let mut schema = without(s, &["schemaName", "schema", "tables"]);
        schema.as_object_mut().ok_or_else(not_one)?.insert("tables".to_string(), Value::Object(tables));
        schemas.insert(name.to_string(), schema);
    }
    Ok(Value::Object(schemas))
}

/// a mapping without these keys, its numbers as text
fn without(v: &Value, keys: &[&str]) -> Value {
    let mut m = Map::new();
    for (k, x) in v.as_object().into_iter().flatten() {
        if !keys.contains(&k.as_str()) {
            m.insert(k.clone(), text(x));
        }
    }
    Value::Object(m)
}

fn text(v: &Value) -> Value {
    match v {
        Value::Number(n) => Value::String(n.to_string()),
        Value::Array(a) => Value::Array(a.iter().map(text).collect()),
        Value::Object(o) => Value::Object(o.iter().map(|(k, x)| (k.clone(), text(x))).collect()),
        other => other.clone(),
    }
}

/// the names of a mapping's mapping, both sides', sorted
fn names<'a>(b: Option<&'a Value>, a: Option<&'a Value>) -> BTreeSet<&'a String> {
    b.into_iter().chain(a).filter_map(Value::as_object).flat_map(|m| m.keys()).collect()
}

fn judge(b: &Value, a: &Value, r: &mut Rollout) {
    for s in names(Some(b), Some(a)) {
        match (b.get(s), a.get(s)) {
            (Some(_), None) => r.no(tr!("rollout.schema_dropped", schema = s)),
            (Some(bs), Some(sa)) => {
                for t in names(bs.get("tables"), sa.get("tables")) {
                    let table = format!("{}.{}", s, t);
                    match (bs["tables"].get(t), sa["tables"].get(t)) {
                        (Some(_), None) => r.no(tr!("rollout.table_dropped", table = table)),
                        (Some(bt), Some(at)) => judge_table(s, t, &table, bt, at, r),
                        _ => {} // a table added
                    }
                }
            }
            _ => {} // a schema added
        }
    }
}

/// a column, as the verdict reads it
struct Col<'a> {
    ctype: &'a str,
    nullable: bool,
    default: Option<&'a str>,
    pk: bool,
    fk: Option<&'a Value>,
}

impl<'a> Col<'a> {
    fn of(c: &'a Value) -> Col<'a> {
        let k = c.get("constraint");
        Col {
            ctype: c.get("type").and_then(Value::as_str).unwrap_or(""),
            // no constraint, or one that does not say: nullable, as a schema file reads it
            nullable: k.and_then(|k| k.get("nullable")).and_then(Value::as_bool).unwrap_or(true),
            default: c.get("defaultValue").and_then(Value::as_str),
            pk: k.and_then(|k| k.get("primaryKey")).and_then(Value::as_bool).unwrap_or(false),
            fk: k.and_then(|k| k.get("foreignKey")).filter(|f| !f.is_null()),
        }
    }

    /// a serial's sequence fills it: a default all the same
    fn has_default(&self) -> bool {
        self.default.is_some() || matches!(self.ctype.to_lowercase().as_str(),
            "serial" | "serial4" | "bigserial" | "serial8" | "smallserial" | "serial2")
    }
}

fn judge_table(s: &str, t: &str, table: &str, bt: &Value, at: &Value, r: &mut Rollout) {
    let (bc, ac) = (bt.get("columns"), at.get("columns"));
    let mut new = BTreeSet::new();
    for c in names(bc, ac) {
        match (bc.and_then(|m| m.get(c)), ac.and_then(|m| m.get(c))) {
            (Some(_), None) => r.no(tr!("rollout.column_dropped", table = table, column = c)),
            (None, Some(x)) => {
                new.insert(c.clone());
                let x = Col::of(x);
                if x.pk {
                    r.no(tr!("rollout.key_changed", table = table, column = c));
                } else if !x.nullable && !x.has_default() {
                    r.no(tr!("rollout.added_not_null", table = table, column = c));
                } else {
                    r.added.push(Added { schema: s.to_string(), table: t.to_string(), column: c.clone(),
                        default: x.default.map(str::to_string), nullable: x.nullable });
                }
            }
            (Some(y), Some(x)) => {
                let (y, x) = (Col::of(y), Col::of(x));
                if !widens(y.ctype, x.ctype) {
                    r.no(tr!("rollout.type_changed", table = table, column = c, from = y.ctype, to = x.ctype));
                }
                if y.nullable && !x.nullable {
                    r.no(tr!("rollout.set_not_null", table = table, column = c));
                }
                if y.pk != x.pk {
                    r.no(tr!("rollout.key_changed", table = table, column = c));
                }
                if x.fk.is_some() && x.fk != y.fk {
                    r.no(tr!("rollout.foreign_key", table = table, column = c));
                }
            }
            (None, None) => {}
        }
    }
    let (bi, ai) = (indexes(bc), indexes(ac));
    for (name, (unique, cols)) in &ai {
        let made_unique = *unique && match bi.get(name) {
            None => !cols.is_subset(&new),
            Some((was, before)) => !was || before != cols,
        };
        if made_unique {
            r.no(tr!("rollout.unique", table = table, index = name));
        }
    }
}

/// a table's indexes, by name: unique, and their columns - a snapshot's columns say theirs
fn indexes(columns: Option<&Value>) -> BTreeMap<String, (bool, BTreeSet<String>)> {
    let mut ix: BTreeMap<String, (bool, BTreeSet<String>)> = BTreeMap::new();
    for (c, v) in columns.and_then(Value::as_object).into_iter().flatten() {
        let Some(i) = v.get("index") else { continue };
        let name = i.get("name").and_then(Value::as_str).unwrap_or("");
        // `+` or none: an index of its own, named by SchemaGuard
        let name = if name.is_empty() || name == "+" { format!("+{}", c) } else { name.to_string() };
        let e = ix.entry(name).or_default();
        e.0 |= i.get("unique").and_then(Value::as_bool).unwrap_or(false);
        e.1.insert(c.clone());
    }
    ix
}

/// [rollout] Whether every value of a column of type `from` is one of `to`: the same type, a
/// longer length or a larger precision, no length at all, a wider integer or float, a char to a
/// varchar or text. As SchemaGuard reads the names (int4 is integer and serial), but a length
/// set where there was none is a narrowing, and numeric(p,s) widens when neither its integer
/// digits nor its scale shrink
pub fn widens(from: &str, to: &str) -> bool {
    let (fb, fs, fsc) = parse_type(from);
    let (tb, ts, tsc) = parse_type(to);
    if fb == tb {
        return match (fs, ts) {
            (None, None) => true,
            (Some(_), None) => true,
            (None, Some(_)) => false,
            (Some(f), Some(t)) if fb == "numeric" => {
                let (fsc, tsc) = (fsc.unwrap_or(0), tsc.unwrap_or(0));
                tsc >= fsc && t - tsc >= f - fsc
            }
            (Some(f), Some(t)) => t >= f,
        };
    }
    match (fb.as_str(), tb.as_str()) {
        ("int2", "int4") | ("int2", "int8") | ("int4", "int8") | ("float4", "float8") => true,
        ("varchar", "text") | ("char", "text") => true,
        ("char", "varchar") => match (fs, ts) {
            (_, None) => true,
            (Some(f), Some(t)) => t >= f,
            (None, Some(_)) => false,
        },
        _ => false,
    }
}

/// a type's base name, as one name for its synonyms, its length or precision, and its scale;
/// a char without a length is char(1)
fn parse_type(t: &str) -> (String, Option<i64>, Option<i64>) {
    let t = t.trim().to_lowercase();
    let (base, params) = match t.find('(') {
        Some(i) => (t[..i].trim().to_string(), t[i + 1..].trim_end_matches(')').to_string()),
        None => (t.clone(), String::new()),
    };
    let mut p = params.split(',').map(|x| x.trim().parse::<i64>().ok());
    let (mut size, scale) = (p.next().flatten(), p.next().flatten());
    let base = match base.as_str() {
        "int" | "int4" | "integer" | "serial" | "serial4" => "int4",
        "int8" | "bigint" | "bigserial" | "serial8" => "int8",
        "int2" | "smallint" | "smallserial" | "serial2" => "int2",
        "float4" | "real" => "float4",
        "float" | "float8" | "double precision" | "double" => "float8",
        "bool" | "boolean" => "bool",
        "varchar" | "character varying" => "varchar",
        "char" | "character" | "bpchar" => "char",
        "numeric" | "decimal" => "numeric",
        "timestamptz" | "timestamp with time zone" => "timestamptz",
        "timestamp" | "timestamp without time zone" => "timestamp",
        "timetz" | "time with time zone" => "timetz",
        "time" | "time without time zone" => "time",
        other => other,
    }.to_string();
    if base == "char" && size.is_none() {
        size = Some(1);
    }
    (base, size, scale)
}

/// [rollout] The mark of the database a snapshot is taken of, from sge's history where the run
/// writes it: none without one
#[cfg(feature = "postgres")]
pub(crate) async fn mark(db: &tokio_postgres::Client, cfg: &crate::dbm_cfg::ConfigMap) -> Result<Option<Mark>, String> {
    let table = format!("{}.{}", cfg.schema(), cfg.history_table_name());
    let there: bool = db.query_one("select to_regclass($1) is not null", &[&table]).await
        .map_err(|e| tr!("rollout.history", err = crate::dbm_pg::pg(&e)))?.get(0);
    if !there {
        return Ok(None);
    }
    // the rows the run writes for this database, as `info` reads them: not the cluster's own
    let mut sql = format!("select source_type::text, version, coalesce(script_tag, '') from {} \
        where ok and source_type in ('V', 'R') and coalesce(msg, '') not like 'yt:%' and target = $1", table);
    // as the run writes it
    let target = crate::dbm_log::tlim(&cfg.target(), crate::SRC_T_M_LEN);
    let catalog = cfg.get_opt("db_catalog").map(|c| crate::dbm_log::tlim(&c, crate::SLT_C_LEN));
    let mut args: Vec<&(dyn tokio_postgres::types::ToSql + Sync)> = vec![&target];
    if let Some(c) = &catalog {
        sql.push_str(" and catalog = $2");
        args.push(c);
    }
    sql.push_str(" order by executed_on, id");
    let rows = db.query(sql.as_str(), &args).await.map_err(|e| tr!("rollout.history", err = crate::dbm_pg::pg(&e)))?;
    let mut m = Mark::default();
    let mut top: Option<semver::Version> = None;
    for r in rows {
        let (kind, version, tag): (String, String, String) = (r.get(0), r.get(1), r.get(2));
        if kind == "V" {
            let v = crate::dbm_files::semver_parse(&version).unwrap_or(semver::Version::new(0, 0, 0));
            if top.as_ref().is_none_or(|t| v >= *t) {
                top = Some(v);
                m.version = version;
            }
        } else {
            m.tag = tag;
        }
    }
    Ok(if m == Mark::default() { None } else { Some(m) })
}

#[cfg(test)]
#[path = "dbm_rollout_test.rs"]
mod tests;
