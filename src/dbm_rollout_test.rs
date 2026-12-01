// Copyright (c) 2024 Vladimir Krinitsyn (DBinvent.com)
//! [rollout] dbm_rollout's tests: the types that widen, a snapshot's mark, the verdict of each
//! change the rules name, the diff file written and read back, the patch that makes the
//! snapshot after of the one before - and, on a database of the test's own, a snapshot's
//! indexes and mark, two migrations' diff

use super::*;
use diff_doc::MismatchDocMut;

fn en() {
    crate::i18n::set_lang("en");
}

/// a snapshot as `sge snapshot` writes one: its mark, then the schemas
fn snap(mark: &str, schemas: &str) -> String {
    format!("{}database:\n{}", mark, schemas)
}

const BEFORE: &str = r#"- schemaName: app
  owner: o
  tables:
  - table:
      tableName: t
      description: the orders
      columns:
      - column: {name: id, type: serial, constraint: {primaryKey: true, nullable: false}}
      - column: {name: name, type: varchar(50)}
      - column: {name: code, type: varchar(20), index: {name: t_code_ix}}
      - column: {name: num, type: int4}
      - column: {name: ref, type: int4}
  - table:
      tableName: k
      columns:
      - column: {name: a, type: int4, constraint: {primaryKey: true, nullable: false}}
      - column: {name: b, type: text}
- schemaName: old
  tables:
  - table:
      tableName: x
      columns:
      - column: {name: "y", type: text}
"#;

/// every change the rules call compatible, at once
const COMPATIBLE: &str = r#"- schemaName: app
  owner: o
  tables:
  - table:
      tableName: t
      description: the orders, and more
      columns:
      - column: {name: id, type: serial, constraint: {primaryKey: true, nullable: false}}
      - column: {name: name, type: varchar(80), index: {name: t_name_ix}}
      - column: {name: code, type: varchar(20), defaultValue: "'c'::character varying", index: {name: t_code_ix}}
      - column: {name: num, type: int8}
      - column: {name: ref, type: int4}
      - column: {name: note, type: text}
      - column: {name: state, type: text, defaultValue: "'new'::text", constraint: {nullable: false}}
      - column: {name: tag, type: text, index: {name: t_tag_uq, unique: true}}
  - table:
      tableName: k
      columns:
      - column: {name: a, type: int4, constraint: {primaryKey: true, nullable: false}}
      - column: {name: b, type: text}
  - table:
      tableName: nn
      columns:
      - column: {name: z, type: int4, constraint: {nullable: false}}
- schemaName: old
  tables:
  - table:
      tableName: x
      columns:
      - column: {name: "y", type: text}
- schemaName: fresh
  tables: []
"#;

/// every change the rules do not, at once
const INCOMPATIBLE: &str = r#"- schemaName: app
  owner: o
  tables:
  - table:
      tableName: t
      columns:
      - column: {name: id, type: serial, constraint: {primaryKey: true, nullable: false}}
      - column: {name: name, type: varchar(20), constraint: {nullable: false}, index: {name: t_name_uq, unique: true}}
      - column: {name: kode, type: varchar(20), index: {name: t_code_ix}}
      - column: {name: num, type: int4, constraint: {primaryKey: true, nullable: false}}
      - column: {name: ref, type: int4, constraint: {nullable: true, foreignKey: {references: app.k(a)}}}
      - column: {name: must, type: int4, constraint: {nullable: false}}
"#;

#[test]
fn a_type_widens_or_not() {
    for (from, to) in [("int4", "int8"), ("integer", "bigint"), ("serial", "bigserial"), ("int2", "int4"), ("smallint", "int8"),
        ("float4", "float8"), ("real", "double precision"), ("varchar(20)", "varchar(80)"), ("varchar(20)", "varchar"),
        ("varchar(20)", "text"), ("character varying(5)", "varchar(5)"), ("bpchar", "varchar(1)"), ("char(3)", "text"),
        ("char(3)", "char(4)"), ("numeric(10,2)", "numeric(12,3)"), ("numeric(10,2)", "numeric"), ("numeric(10)", "numeric(12,2)"),
        ("text", "text"), ("timestamp", "timestamp without time zone"), ("int4", "serial")] {
        assert!(widens(from, to), "{} -> {}", from, to);
    }
    for (from, to) in [("int8", "int4"), ("varchar(80)", "varchar(20)"), ("varchar", "varchar(20)"), ("text", "varchar"),
        ("numeric(10,2)", "numeric(10,3)"), ("numeric(10,2)", "numeric(11,1)"), ("numeric", "numeric(10,2)"),
        ("int4", "text"), ("int4", "numeric(20)"), ("timestamp", "timestamptz"), ("char(4)", "varchar(3)"), ("float8", "float4"),
        ("json", "jsonb"), ("bool", "int2")] {
        assert!(!widens(from, to), "{} -> {}", from, to);
    }
}

#[test]
fn a_snapshot_starts_with_its_mark() {
    let m = Mark { version: "1.4.0".into(), tag: "v1.4 it's".into() };
    let line = m.line();
    assert_eq!(line, "# sge-mark: {\"version\":\"1.4.0\",\"tag\":\"v1.4 it's\"}\n");
    assert_eq!(Mark::of(&snap(&line, BEFORE)), Some(m));
    assert_eq!(Mark::default().line(), "", "no history: no mark");
    assert_eq!(Mark::of(&snap("# PROJ-1 a comment first\n# sge-mark: {\"version\":\"2\"}\n", BEFORE)),
        Some(Mark { version: "2".into(), tag: String::new() }), "among the comments a file starts with");
    assert_eq!(Mark::of(&snap("", BEFORE)), None);
    // a column named as a YAML 1.1 word: sge's snapshot quotes it, an unquoted one is no name
    let e = diff(&BEFORE.replace("\"y\"", "y"), &snap("", BEFORE));
    assert!(e.is_err());
    assert_eq!(Mark::of(&format!("database:\n# sge-mark: {{\"version\":\"9\"}}\n{}", BEFORE)), None, "only before the schemas");
    // a schema file still: the mark is a comment
    let doc = yaml_rust2::YamlLoader::load_from_str(&snap(&line, BEFORE)).unwrap().remove(0);
    assert!(!doc["database"].is_badvalue());
}

#[test]
fn a_compatible_change_and_its_added_columns() {
    en();
    let r = diff(&snap("# sge-mark: {\"version\":\"1.1\",\"tag\":\"a\"}\n", BEFORE),
        &snap("# sge-mark: {\"version\":\"1.2\",\"tag\":\"b\"}\n", COMPATIBLE)).unwrap();
    assert!(r.compatible, "{:?}", r.incompatible);
    assert!(r.incompatible.is_empty());
    assert_eq!(r.from, Some(Mark { version: "1.1".into(), tag: "a".into() }));
    assert_eq!(r.to, Some(Mark { version: "1.2".into(), tag: "b".into() }));
    let added = |c: &str, default: Option<&str>, nullable: bool| Added { schema: "app".into(), table: "t".into(),
        column: c.into(), default: default.map(str::to_string), nullable };
    assert_eq!(r.added, [added("note", None, true), added("state", Some("'new'::text"), false), added("tag", None, true)],
        "a new table's columns are not: a table there before has them");
    assert!(!r.is_empty());
}

#[test]
fn each_incompatible_change_is_a_line() {
    en();
    let r = diff(&snap("", BEFORE), &snap("", INCOMPATIBLE)).unwrap();
    assert!(!r.compatible);
    let all = r.incompatible.join("\n");
    for line in ["schema old dropped", "app.k: table dropped", "app.t: column code dropped (a rename is a drop and an add)",
        "app.t: column name from varchar(50) to varchar(20), not a widening", "app.t: column name made NOT NULL",
        "app.t: column must added NOT NULL without a default", "app.t: the primary key changed at column num",
        "app.t: column ref given a foreign key", "app.t: unique index t_name_uq on columns there before"] {
        assert!(r.incompatible.iter().any(|l| l == line), "{}:\n{}", line, all);
    }
    assert_eq!(r.incompatible.len(), 10, "num made NOT NULL too:\n{}", all);
    assert_eq!(r.added.iter().map(|a| a.column.as_str()).collect::<Vec<_>>(), ["kode"], "a rename's new name");
    assert_eq!(r.from, None);
}

#[test]
fn the_same_schema_is_no_change_and_a_unique_index_made_or_moved_is() {
    en();
    let r = diff(&snap("", BEFORE), &snap("", BEFORE)).unwrap();
    assert!(r.compatible && r.is_empty() && r.added.is_empty(), "{:?}", r);
    // the snapshot's order is not a change: a table and a column listed elsewhere
    let moved = BEFORE.replace("      - column: {name: num, type: int4}\n", "")
        .replace("      - column: {name: ref, type: int4}\n", "      - column: {name: ref, type: int4}\n      - column: {name: num, type: int4}\n");
    assert!(diff(&snap("", BEFORE), &snap("", &moved)).unwrap().is_empty());
    // an index made unique; one dropped or a non-unique one added is compatible
    let unique = BEFORE.replace("index: {name: t_code_ix}", "index: {name: t_code_ix, unique: true}");
    assert_eq!(diff(&snap("", BEFORE), &snap("", &unique)).unwrap().incompatible,
        ["app.t: unique index t_code_ix on columns there before"]);
    assert!(diff(&snap("", &unique), &snap("", BEFORE)).unwrap().compatible, "made not unique");
    let dropped = BEFORE.replace(", index: {name: t_code_ix}", "");
    assert!(diff(&snap("", BEFORE), &snap("", &dropped)).unwrap().compatible);
    // a unique index of more columns: one there before in it
    let wider = unique.replace("{name: num, type: int4}", "{name: num, type: int4, index: {name: t_code_ix, unique: true}}");
    assert_eq!(diff(&snap("", &unique), &snap("", &wider)).unwrap().incompatible,
        ["app.t: unique index t_code_ix on columns there before"]);
    // a foreign key dropped, NOT NULL dropped, a default dropped: compatible
    let relaxed = INCOMPATIBLE.replace(", foreignKey: {references: app.k(a)}", "")
        .replace("type: varchar(20), constraint: {nullable: false}", "type: varchar(20)");
    let r = diff(&snap("", INCOMPATIBLE), &snap("", &relaxed)).unwrap();
    assert!(r.compatible, "{:?}", r.incompatible);
}

#[test]
fn the_diff_file_is_written_and_read_back_and_its_patch_makes_the_one_after() {
    en();
    let (b, a) = (snap("# sge-mark: {\"version\":\"1.1\"}\n", BEFORE), snap("# sge-mark: {\"version\":\"1.2\"}\n", COMPATIBLE));
    let r = diff(&b, &a).unwrap();
    let text = r.to_yaml().unwrap();
    assert_eq!(text, diff(&b, &a).unwrap().to_yaml().unwrap(), "the same file each time");
    assert!(text.starts_with("from:\n  version: \"1.1\"\nto:\n  version: \"1.2\"\ncompatible: true\nadded:\n"), "{}", text);
    assert_eq!(Rollout::parse(&text).unwrap(), r);
    let bad = diff(&snap("", BEFORE), &snap("", INCOMPATIBLE)).unwrap();
    assert_eq!(Rollout::parse(&bad.to_yaml().unwrap()).unwrap(), bad);
    // a verdict that is not its lines', and not a diff file
    let e = Rollout::parse(&text.replace("compatible: true", "compatible: false")).unwrap_err();
    assert!(e.starts_with("SGE-E709 "), "{}", e);
    assert!(Rollout::parse("- a list").unwrap_err().starts_with("SGE-E708 "));
    // the patch: diff-doc-rs's, of the one before by name, makes the one after
    let patch: diff_doc::diff::Mismatch = serde_json::from_value(r.patch.clone()).unwrap();
    let generic = |s: &str| from_json(&keyed(s, "t").unwrap().to_string()).unwrap();
    let mut doc = generic(&b);
    assert!(patch.apply_mut(&mut doc, true).unwrap().is_empty());
    assert_eq!(doc, generic(&a));
    assert!(text.contains("- p:\n  - \"n\": app\n  - \"n\": tables\n  - \"n\": t\n"), "{}", text);
}

#[test]
fn not_a_snapshot_is_said() {
    en();
    for s in ["tables: []", "database:\n- owner: o\n", "database:\n- schemaName: a\n  tables:\n  - table: {columns: []}\n"] {
        let e = diff(s, &snap("", BEFORE)).unwrap_err();
        assert!(e.starts_with("SGE-E711 ") && e.contains("before"), "{}: {}", s, e);
    }
    let e = diff(&snap("", BEFORE), "database: [").unwrap_err();
    assert!(e.starts_with("SGE-E710 ") && e.contains("after"), "{}", e);
}

/// [rollout] On a database of the test's own: two migrations, a snapshot before and after
/// each - their indexes, their marks from sge's history (the last V version, the R scripts'
/// tag) - a schema file still; the diff of the first compatible, of the second not
#[cfg(feature = "postgres")]
#[tokio::test]
async fn two_migrations_snapshotted_and_compared() {
    use crate::dbm_cfg::ConfigMap;
    let Some(pg) = crate::tests::Pg::start("rollout") else { return };
    en();
    let log = slog::Logger::root(slog::Discard, slog::o!());
    let src = pg.dir.join("src");
    std::fs::create_dir_all(&src).unwrap();
    let cfg = |tag: &str| {
        let mut cfg = ConfigMap::load("").unwrap();
        for (k, v) in [("db_host", &*pg.dir.to_string_lossy()), ("db_port", &pg.port.to_string()), ("db_user", "postgres"),
            ("db_name", "roll"), ("source_dir", &*src.to_string_lossy()), ("createdb", "yes"), ("script_tag", tag)] {
            cfg.insert(&k.to_string(), v);
        }
        cfg
    };
    std::fs::write(src.join("S1__schema.yaml"), r#"database:
  - schema:
    schemaName: app
    tables:
      - table:
          tableName: t
          columns:
            - column: {name: id, type: serial, constraint: {primaryKey: true, nullable: false}}
            - column: {name: code, type: varchar(20), index: {name: t_code_ix}}
            - column: {name: a, type: int4, index: {name: t_ab_ix}}
            - column: {name: b, type: text, index: {name: t_ab_ix}}
            - column: {name: email, type: text, index: {name: t_email_uq, unique: true}}
"#).unwrap();
    // app.w is the scripts' alone: the schema file, applied on every run, leaves it as they make it
    std::fs::write(src.join("V1_1__rows.sql"), "INSERT INTO app.t (code) VALUES ('one');\n\
        CREATE TABLE app.w (n int4, s varchar(10));\n").unwrap();
    std::fs::write(src.join("R1_1__v.sql"), "CREATE OR REPLACE VIEW app.v AS SELECT id FROM app.t;\n").unwrap();

    // nothing yet: no history, no mark
    let (c, conn) = tokio_postgres::connect(&format!("host={} port={} user=postgres dbname=postgres", pg.dir.display(), pg.port),
        tokio_postgres::NoTls).await.unwrap();
    tokio::spawn(conn);
    c.batch_execute("CREATE DATABASE roll").await.unwrap();
    let empty = crate::snapshot_text(cfg("v1"), &[], &log).await.unwrap();
    assert!(!empty.starts_with(MARK), "{}", empty);

    crate::migrate(cfg("v1"), false, &log).await.unwrap();
    let one = crate::snapshot_text(cfg("v1"), &[], &log).await.unwrap();
    assert_eq!(Mark::of(&one), Some(Mark { version: "1.1".into(), tag: "v1".into() }), "{}", one);
    for ix in ["name: t_code_ix", "name: t_ab_ix", "name: t_email_uq"] {
        assert!(one.contains(ix), "{}: {}", ix, one);
    }
    // a schema file still, its indexes the database's
    let again = schema_guard_tokio::parse_yaml_schema(yaml_rust2::YamlLoader::load_from_str(&one).unwrap().remove(0), "S1__snap.yaml").unwrap();
    let t = again.list.iter().find(|s| s.schema_name == "app").unwrap().tables.list.iter().find(|t| t.table_name == "t").unwrap();
    let ix = |c: &str| t.columns.list.iter().find(|x| x.name == c).unwrap().index.clone();
    assert_eq!(ix("a").unwrap().name, "t_ab_ix");
    assert_eq!(ix("b").unwrap().name, "t_ab_ix", "a composite index: its columns by its name");
    assert_eq!(ix("email").unwrap().unique, Some(true));
    assert_eq!(ix("id"), None, "the primary key's index is the column's primaryKey");

    // a compatible migration: a column with a default, types widened, an index; the R script
    // changed - its columns not - runs again, with its tag
    std::fs::write(src.join("V1_2__more.sql"), "ALTER TABLE app.t ADD COLUMN state text NOT NULL DEFAULT 'new';\n\
        ALTER TABLE app.w ALTER COLUMN n TYPE int8, ALTER COLUMN s TYPE varchar(30);\nCREATE INDEX t_state_ix ON app.t (state);\n").unwrap();
    std::fs::write(src.join("R1_1__v.sql"), "CREATE OR REPLACE VIEW app.v AS SELECT id FROM app.t WHERE id > 0;\n").unwrap();
    crate::migrate(cfg("v2"), false, &log).await.unwrap();
    let two = crate::snapshot_text(cfg("v2"), &[], &log).await.unwrap();
    let r = diff(&one, &two).unwrap();
    assert!(r.compatible, "{:?}\n{}", r.incompatible, two);
    assert_eq!(r.from.as_ref().map(|m| m.version.as_str()), Some("1.1"));
    assert_eq!(r.to, Some(Mark { version: "1.2".into(), tag: "v2".into() }));
    assert!(two.contains("name: t_state_ix") && two.contains("type: int8") && two.contains("type: varchar(30)"), "{}", two);
    assert_eq!(r.added, [Added { schema: "app".into(), table: "t".into(), column: "state".into(),
        default: Some("'new'::text".into()), nullable: false }]);

    // an incompatible one: a column dropped, a unique index on one there before; the R script
    // as it was - the tag it ran with stays
    // - and one of two columns, first by name: code shows its strictest, of the fewest columns
    std::fs::write(src.join("V1_3__less.sql"), "ALTER TABLE app.t DROP COLUMN b;\nCREATE UNIQUE INDEX t_code_uq ON app.t (code);\n\
        CREATE UNIQUE INDEX t_a_code_uq ON app.t (a, code);\n").unwrap();
    crate::migrate(cfg("v3"), false, &log).await.unwrap();
    let three = crate::snapshot_text(cfg("v3"), &[], &log).await.unwrap();
    let r = diff(&two, &three).unwrap();
    assert!(r.incompatible.contains(&"app.t: column b dropped (a rename is a drop and an add)".to_string()), "{:?}", r.incompatible);
    assert!(r.incompatible.contains(&"app.t: unique index t_code_uq on columns there before".to_string()), "{:?}\n{}", r.incompatible, three);
    assert!(r.incompatible.contains(&"app.t: unique index t_a_code_uq on columns there before".to_string()), "{:?}\n{}", r.incompatible, three);
    assert_eq!(r.to, Some(Mark { version: "1.3".into(), tag: "v2".into() }));
}
