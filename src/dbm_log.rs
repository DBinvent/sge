// Copyright (c) 2024 Vladimir Krinitsyn (DBinvent.com)
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::Command;
use std::result::Result;

use tokio_postgres::{Client, Transaction};
use serde::Serialize;
use slog::Logger;

use crate::dbm_cfg::ConfigMap;
use schema_guard_tokio::loader::PgColumnDfn;
use crate::*;
use chrono::{DateTime, Utc};
use semver::Version;
use std::fs::{File, OpenOptions};
use std::time::Instant;
use md5::{Digest, Md5};
use schema_guard_tokio::column::{Column, Constr, ForeignKey, Index};
use schema_guard_tokio::loader::PgTable;
use schema_guard_tokio::schema::Schema;
use schema_guard_tokio::table::Table;
use schema_guard_tokio::utils::OrderedHashMap;
use crate::dbm_etl::Etl;
use crate::dbm_files::semver_parse;

/// loaded from DB or stored to DB, see [STATEMENT_LOG_TBL] and [STATEMENT_LOG_TABLE_YML] for table defenition
#[derive(Debug, Clone, Serialize)]
pub(crate) struct StatementLog {
    /// [transient] log: schema.table
    #[serde(skip_serializing)]
    pub table: String,
    /// [transient] will be used to calculate took sec
    #[serde(skip_serializing)]
    pub started: Instant,
    /// [transient] to ignode on save
    #[serde(skip_serializing)]
    pub dry_run: bool,
    /// [transient] [yt] each row committed as it is written
    #[serde(skip_serializing)]
    pub commit_each: bool,
    pub id: i32,
    /// filename
    pub source: String,
    /// target is a database name, or empty string if the log schema on same database
    /// or environment(dev|prod)+host(node)+database for orchestration configuration
    pub target: String,
    pub source_type: char,
    pub version: String,
    pub checksum: String,
    /// set of schemas i.e. module (microservice)
    pub catalog: String,
    pub script_tag: String,
    pub executed_by: String,
    pub ok: bool,
    pub msg: String,
    pub took_sec: i64,
    pub size: i64,
}

/// source_type||version: file, checksum
pub(crate) type LogSchemaType = HashMap<String, (String, String)>;

#[derive(Debug, Clone, Serialize)]
pub(crate) struct LogVer {
    #[serde(skip)]
    pub ver: Version,
    pub version: String,
    pub successful: bool,
    pub script_tag: String,
    pub executed_by: String,
    #[serde(with = "my_date_format")]
    pub executed_on: DateTime<Utc>,
}

mod my_date_format {
    use chrono::{DateTime, NaiveDateTime, Utc};
    use serde::{self, Deserialize, Deserializer, Serializer};

    const FORMAT: &str = "%Y-%m-%d %H:%M:%S";

    pub fn serialize<S>(date: &DateTime<Utc>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let s = format!("{}", date.format(FORMAT));
        serializer.serialize_str(&s)
    }

    #[allow(dead_code)]
    pub fn deserialize<'de, D>(deserializer: D) -> Result<DateTime<Utc>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        NaiveDateTime::parse_from_str(&s, FORMAT)
            .map_err(serde::de::Error::custom)
            .map(|d| d.and_utc())
    }
}

type SortedStatementLog = HashMap<String, HashMap<String, LogVer>>;

/// [yaml] the YAML sge prints: the history listing and the snapshot (`info`)
fn to_yaml<T: Serialize>(value: &T) -> Result<String, String> {
    serde_saphyr::to_string(value)
        .map_err(|e| tr!("log.yaml", err = e))
}

impl StatementLog {

    /// load impl
    #[inline]
    pub(crate) async fn load_formatted(cfg: &ConfigMap, log_client: &mut Client) -> Result<String, String> {
        let logs = StatementLog::load_ok(log_client, cfg).await?;
        if cfg.get("out_format").as_str() == "json" {
            serde_json::to_string(&logs)
                .map_err(|e| tr!("log.json", err = e))
        } else {
            to_yaml(&logs)
        }
    }

    /// select table for update -- row level lock
    #[inline]
    pub(crate) async fn load_all(
        t: &mut Transaction<'_>,
        dry_run: bool,
        cfg: &ConfigMap,
    ) -> Result<LogSchemaType, String> {
        let log_st = format!("{}.{}", cfg.schema(), cfg.history_table_name());
        let lock = format!(
            "select version from {} where target = $1 and source_type='S' and source = '{}' {}",
            log_st,
            BASELINE,
            if dry_run { "" } else { "for update" }
        );
        let target = cfg.target();
        let mut res = HashMap::new();
        match t.query(lock.as_str(), &[&target]).await {
            Ok(_) => {
                let sql = format!(
                    "select source_type||version, source, checksum, source_type from {} \
                     where target = $1 and ok and coalesce(msg, '') not like 'yt:%'",
                    log_st
                );
                match t.query(sql.as_str(), &[&target]).await {
                    Ok(v) => {
                        for r in v {
                            let key: String = r.get(0);
                            let val: String = r.get(1);
                            let checksum: Option<String> = r.get(2);
                            let checksum = checksum.unwrap_or_default();
                            let source_type: String = r.get(3);
                            if source_type.as_str() == "D" {
                                res.insert(val.clone(), (val, checksum));
                            } else {
                                res.insert(key, (val, checksum));
                            }
                        }
                        Ok(res)
                    }
                    Err(e) => Err(tr!("log.select", sql = sql, err = crate::dbm_pg::pg(&e))),
                }
            }
            Err(e) => {
                if dry_run {
                    Ok(res)
                } else {
                    Err(tr!("log.lock", sql = lock, err = crate::dbm_pg::pg(&e)))
                }
            }
        }
    }

    /// select table for update -- row level lock
    // map: db_name(target) -> catalog (schemas) -> max(version)/
    #[inline]
    #[allow(unused_mut)]
    #[cfg(test)]
    pub(crate) async fn status_for_test(t: &mut Client, cfg: &ConfigMap) -> Result<SortedStatementLog, String> {
        StatementLog::load_ok(t, cfg).await
    }

    async fn load_ok(t: &mut Client, cfg: &ConfigMap) -> Result<SortedStatementLog, String> {
        let mut sql = format!(
            "select target, catalog, version, script_tag, executed_by, executed_on, ok from {}.{} \
             where version <> 'baseline' and coalesce(msg, '') not like 'yt:%' ",
            cfg.schema(),
            cfg.history_table_name()
        );
        cfg.write(&mut sql, "_db", "target", "and");
        cfg.write(&mut sql, "_db", "catalog", "and");
        sql.insert_str(sql.len() - 1, " order by executed_on, id");
        match t.query(sql.as_str(), &[]).await {
            Ok(v) => {
                let mut targets = HashMap::new();
                for r in v {
                    let target: String = r.get(0);
                    let catalog: String = r.get(1);
                    let version: String = r.get(2);
                    let script_tag: String = r.get(3);
                    let executed_by: String = r.get(4);
                    let executed_on: DateTime<Utc> = r.get(5);
                    let successful: bool = r.get(6);

                    let sl = LogVer {
                        ver: match semver_parse(version.as_str()) {
                            Ok(v) => v,
                            Err(_) => Version::new(0, 0, 0),
                        },
                        version,
                        successful,
                        script_tag,
                        executed_by,
                        executed_on,
                    };

                    match targets.get_mut(&target) {
                        None => {
                            let mut catalogs = HashMap::new();
                            let t = target.clone();
                            catalogs.insert(catalog.clone(), sl);
                            targets.insert(t, catalogs);
                        }
                        Some(ts) => match ts.get(catalog.as_str()) {
                            None => {
                                ts.insert(catalog.clone(), sl);
                            }
                            Some(s) => {
                                if sl.ver > s.ver {
                                    ts.insert(catalog.clone(), sl);
                                }
                            }
                        },
                    }
                }

                Ok(targets)
            }
            Err(e) => Err(tr!("log.select", sql = sql, err = crate::dbm_pg::pg(&e))),
        }
    }

    /// create a default [StatementLog] pointed to schema-table (transient field)
    pub(crate) fn new(cfg: &ConfigMap) -> Self {
        StatementLog {
            table: format!("{}.{}", cfg.schema(), cfg.history_table_name()),
            started: Instant::now(),
            dry_run: cfg.is_dry_run(),
            commit_each: crate::dbm_yt::enabled(cfg),
            id: 0,
            source: "baseline".to_string(),
            target: tlim(&cfg.target(), SRC_T_M_LEN),
            source_type: ' ',
            version: "0".to_string(),
            checksum: "".into(),
            catalog: tlim(&cfg.get("db_catalog"), SLT_C_LEN),
            // [git] An explicit `script_tag` always wins; otherwise a git source
            // supplies the commit it deployed from. Without this the history
            // records *that* a script ran but not which revision it came from,
            // which is the one question a git source exists to answer.
            script_tag: tlim(
                &match cfg.get("script_tag") {
                    t if !t.trim().is_empty() => t,
                    _ => crate::dbm_git::revision().unwrap_or_default(),
                },
                SLT_C_LEN,
            ),
            executed_by: tlim(&cfg.get("executed_by"), SLT_C_LEN),
            ok: false,
            msg: "".to_string(),
            took_sec: 0,
            size: 0
        }
    }

    /// create an instance [StatementLog]
    pub(crate) fn instance(&self, code: char, version: &str, dir: &str, file: &String) -> Self {
        let mut insta = self.clone();
        insta.source_type = code;
        insta.version = tlim(version, SLT_C_LEN);
        insta.source = tlim(file, SRC_T_M_LEN);
        insta.checksum = if file.as_str() == BASELINE || code == 'a' || code == 'A' {
            "".into()
        } else {
            let file = if !dir.is_empty() {
                format!("{}{}{}", dir, if dir.as_bytes()[dir.len()-1] == b'/' {""} else {"/"}, file)
            } else { file.into() };
            match fs::File::open(file) {
                Ok(mut file) => {
                    if let Ok(meta) = file.metadata() {
                        insta.size = meta.len() as i64;
                    }
                    hash_md5(&mut file)
                },
                Err(e) => e.to_string(),
            }
        };
        insta.started = Instant::now();
        insta
    }

    /// deploy after file if set
    #[inline]
    pub(crate) async fn after(
        &self,
        key: &str,
        files: &FilesMap,
        logs: &LogSchemaType,
        cfg: &ConfigMap,
        t: Option<&mut Transaction<'_>>, // ids: &Vec<i32>,
        log: &Logger,
    ) -> Result<(), String> {
        if let Some((va, afile)) = files.after.get_key_value(key) {
            if afile.ends_with(cfg.get(key).as_str()) {
                let _ = self.instance(' ', va, "", afile)
                    .deploy(logs, cfg, t, &mut None,  false, log).await?;
            }
        }
        Ok(())
    }

    /// deploy a file by psql call and store results
    #[inline]
    pub(crate) async fn deploy(
        &self,
        logs: &LogSchemaType,
        cfg: &ConfigMap,
        t: Option<&mut Transaction<'_>>,
        clog_t: &mut Option<Transaction<'_>>, // copy_log_client
        // _id: &Vec<i32>,
        persist: bool,
        log: &Logger,
    ) -> Result<i32, String> {
        let key = format!("{}{}", self.source_type, self.version);
        if let Some((_sl_file, checks)) = logs.get(&key) {
            if self.checksum == *checks {
                return Ok(0);
            } else if self.source_type == 'V' || self.source_type == 'P' {
                return if cfg.get_bool("checksum", false) {
                    // checksum different
                    Err(tr!("log.checksum", version = self.version, file = self.source))
                } else {
                    Ok(0)
                };
            }
        };
        if self.dry_run {
            self.dry_write(cfg, log)
        } else {
            let mut cmd = Command::new("psql");
            let dir = cfg.get("source_dir");
            if !dir.is_empty() {
                cmd.current_dir(dir.as_str());
            }
            // [tls] TLS as libpq reads it from the environment, like PGPASSWORD below.
            // A service file (PGSERVICEFILE) carried these before: written with the
            // password into a predictable file in /tmp, and - no service named - never
            // read by psql at all.
            for (key, var) in [("db_sslmode", "PGSSLMODE"), ("db_sslrootcert", "PGSSLROOTCERT"),
                ("db_sslcert", "PGSSLCERT"), ("db_sslkey", "PGSSLKEY")].iter() {
                if let Some(v) = cfg.get_opt(key) {
                    cmd.env(var, v);
                }
            }
            if let Some(port) = cfg.get_opt("db_port") {
                cmd.arg(format!("-p{}", port));
            }
            if let Some(user) = cfg.get_opt("db_user") {
                cmd.env("PGUSER", user);
            }
            if let Some(pgpass) = cfg.get_opt("db_password") {
                cmd.env("PGPASSWORD", pgpass);
            }
            if crate::dbm_yt::enabled(cfg) {
                cmd.env("PGAPPNAME", crate::dbm_yt::PSQL_APP);
            }
            let single_transaction = if self.source_type == 'V' {
                match cfg.get_opt("version_transaction") {
                    Some(t) => t.as_str() == "single",
                    None => find_single_transaction(self.source.as_str()),
                }
            } else {
                true
            };
            if single_transaction {
                cmd.arg("-1"); // --single-transaction
            }
            debug!(log, "{}", match &t {
                None => tr!("log.executing_no_history", file = self.source),
                _ => tr!("log.executing", file = self.source),
            });
            match cmd
                .arg(format!("--dbname={}", cfg.get("db_name")))
                .arg(format!("--host={}", cfg.get("db_host")))
                .arg("-X") //  do not read startup file (~/.psqlrc)
                .arg("-v")
                .arg("ON_ERROR_STOP=1")
                .arg("-f")
                .arg(&self.source)
                .output()
            {
                Ok(output) => {
                    if output.status.success() {
                        info!(log, "{}", tr!("log.ok", file = self.source));
                        let msg = trim_output(&output.stdout);
                        if !msg.is_empty() {
                            info!(log, "[{}]", msg);
                        }
                        let emsg = trim_output(&output.stderr);
                        if !emsg.is_empty() {
                            if persist {
                                error!(log, "psql({})> {}", self.source, emsg);
                            } else {
                                info!(log, "psql({})> {}", self.source, emsg);
                            }
                        }
                        if persist {
                            self.persist(None, t, clog_t).await
                        } else { Ok(0)}
                    } else {
                        // the history keeps psql's own words: one database's history is
                        // read in more than one language
                        let msg = format!(
                            "{} : {} {}",
                            self.source,
                            trim_output(&output.stdout),
                            trim_output(&output.stderr)
                        );
                        error!(log, "{}", tr!("log.psql_failed", file = self.source,
                            out = trim_output(&output.stdout), err = trim_output(&output.stderr)));
                        if persist {
                            self.persist(Some(msg), t, clog_t).await
                        } else { Ok(0)}
                    }
                }
                Err(e) => {
                    error!(log, "{}", tr!("log.psql_start", file = self.source, err = e));
                    if persist {
                        self.persist(Some(e.to_string()), t, clog_t).await
                    } else { Ok(0)}
                }
            }
        }
    }

    #[inline]
    pub(crate) async fn persist(&self, err: Option<String>,
        t: Option<&mut Transaction<'_>>,
        c: &mut Option<Transaction<'_>>, // copy
    ) -> Result<i32, String> {
        if let Some(x) = c {
            let _ = self.persist_into(err.clone(), Some(x)).await;
        }
        self.persist_into(err, t).await
    }

    #[inline]
    pub(crate) async fn persist_into(&self, err: Option<String>,
        t: Option<&mut Transaction<'_>>,
    ) -> Result<i32, String> {
        let t = match t {
            None => {return Ok(0);}
            Some(t) => t,
        };
        if self.dry_run {
            return match err {
                None => Ok(0),
                Some(e) => Err(e), // forward error
            };
        }
        let took = self.started.elapsed().as_secs();
        let took_sec = if took > i64::MAX as u64 {
            i64::MAX
        } else {
            took as i64
        };
        let (ok, msg) = match &err {
            None => (true, "".into()),
            Some(e) => (false, tlim(e, SRC_T_M_LEN)),
        };
        let sql = format!( "select id from {} where \
            (source_type <> 'D' and target = $1 and source_type = $2 and version = $3) OR \
            (source_type = 'D' and source = $4)", self.table);
        let rows = t.query(sql.as_str(),
            &[&self.target, &self.source_type.to_string(), &self.version, &self.source],
        ).await.map_err(|e| tr!("log.history_write", sql = sql, err = crate::dbm_pg::pg(&e)))?;
        let id = if !rows.is_empty() {
            let id: i32 = rows[0].get(0);
            let sql = format!(
"update {} set ok = $1, msg = $2, took_sec = $3, executed_by = $4,\
 checksum = $5, script_tag = $6, catalog = $7, source = $8, size = $9, \
 executed_on=current_timestamp, times = times+1 where id = $10",
                self.table);
            let _ = t.execute(sql.as_str(), &[
                    &ok, &msg, &took_sec, &self.executed_by, &self.checksum, &self.script_tag, &self.catalog, &self.source, &self.size,
                    &id]).await.map_err(|e| tr!("log.history_write", sql = sql, err = crate::dbm_pg::pg(&e)))?;
            id
        } else {
            let sql = format!(
"insert into {} (target, source_type, source, version, ok, msg, took_sec, executed_by, \
 checksum, script_tag, catalog, size, executed_on, created_on) values ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12, \
 current_timestamp, current_timestamp) returning id",
                self.table);
            let r = t.query_one(sql.as_str(), &[&self.target, &self.source_type.to_string(), &self.source, &self.version,
                    &ok, &msg, &took_sec, &self.executed_by, &self.checksum, &self.script_tag, &self.catalog, &self.size,
                ]).await.map_err(|e| tr!("log.history_write", sql = sql, err = crate::dbm_pg::pg(&e)))?;
            let id: i32 = r.get(0);
            id
        };
        // [yt] A node of a rolling migration can be killed between two scripts, and runs
        // again when it is back: the one it ran must already say so, or it is applied twice.
        // The history's lock goes with the commit, and is taken again.
        if self.commit_each {
            let write = |e: tokio_postgres::Error| tr!("log.history_write", sql = "COMMIT", err = crate::dbm_pg::pg(&e));
            t.batch_execute("COMMIT").await.map_err(write)?;
            t.batch_execute("BEGIN").await.map_err(write)?;
            let lock = format!("select version from {} where target = $1 and source_type='S' and source = '{}' for update",
                self.table, BASELINE);
            t.query(lock.as_str(), &[&self.target]).await.map_err(write)?;
        }
        match err {
            None => Ok(id),
            Some(e) => Err(e)
        }
    }

    #[inline]
    fn dry_write(&self, cfg: &ConfigMap, log: &Logger) -> Result<i32, String> {
        crate::dbm_digest::script(self.source_type, &self.version, &self.source, &cfg.get("source_dir"));
        StatementLog::dry_store(
            cfg.get_opt("dry_run_to"),
            format!("\\i [{}]{} \n", cfg.get("source_dir"), self.source),
            log,
        )
    }

    #[inline]
    pub(crate) fn dry_store(file: Option<String>, sql: String, log: &Logger) -> Result<i32, String> {
        match &file {
            None => {
                if !sql.is_empty() {
                    info!(log, "\n{}", sql);
                }
                Ok(0)
            }
            Some(f) => {
                match OpenOptions::new()
                    
                    .append(true)
                    .create(true)
                    .open(f)
                {
                    Ok(mut file) => match file.write(sql.as_bytes()) {
                        Ok(i) => {
                            let _ = file.sync_all();
                            debug!(log, "{}", tr!("log.generated", bytes = i, file = f));
                            Ok(0)
                        }
                        Err(e) => Err(tr!("log.dump", file = f, err = e)),
                    },
                    Err(e) => Err(tr!("log.dump", file = f, err = e)),
                }
            }
        }
    }
}

#[inline]
fn trim_output(input: &[u8]) -> String {
    String::from_utf8_lossy(input)
        .trim_matches(|c| c == ' ' || c == '\n' || c == '^')
        .into()
}

const SINGLE_TRANSACTION: &str = "--single-transaction=";

fn find_single_transaction(file: &str) -> bool {
    let mut single_transaction: Option<bool> = None;
    if let Ok(file) = File::open(file) {
        let reader = BufReader::new(file);
        for line in reader.lines() {
            match line {
                Ok(l) => {
                    let mut prev = ' ';
                    for (i, c) in l.chars().enumerate() {
                        if c != ' ' {
                            if i + SINGLE_TRANSACTION.len() + 4 > l.len() {
                                break;
                            }
                            if c == '-' && prev == '-' {
                                // found comment line - search for comment
                                if let Some(x) = l.find(SINGLE_TRANSACTION) {
                                    let x = x + SINGLE_TRANSACTION.len() + 5;
                                    // set only if found, otherwise search until sql code starts
                                    if x <= l.len() {
                                        let cm = if x == l.len() {
                                            &l[x - 5..]
                                        } else {
                                            &l[x - 5..x]
                                        };
                                        single_transaction = Some(cm != "false");
                                    } else {
                                        single_transaction = Some(true);
                                    }
                                }
                                break;
                            }
                            if prev == ' ' && c.is_alphabetic() {
                                // found non comment line - breaking search
                                single_transaction = None;
                                break;
                            }
                        }
                        prev = c;
                    }
                    if single_transaction.is_some() {
                        break;
                    }
                }
                Err(_) => {
                    break;
                }
            }
        }
    }
    single_transaction.unwrap_or(true)
}

/// Trim to limit
#[inline]
pub(crate) fn tlim(value: &str, max: usize) -> String {
    if value.len() >= max {
        value[0..max].into()
    } else {
        value.to_string()
    }
}

const BUFFER_SIZE: usize = 1024;

/// Compute digest value for given `Reader` and print it
/// On any error simply return without doing anything
fn hash_md5<R: Read>(reader: &mut R) -> String {
    let mut hasher = Md5::new();
    let mut buffer = [0u8; BUFFER_SIZE];
    loop {
        let n = match reader.read(&mut buffer) {
            Ok(n) => n,
            Err(_) => return "".into(),
        };
        hasher.update(&buffer[..n]);
        if n == 0 || n < BUFFER_SIZE {
            break;
        }
    }
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(&hasher.finalize()[..]) // an MD5 is 16 bytes
}


#[derive(Debug, Clone, Serialize)]
pub(crate) struct LoadResult {
    /// [mapping] the vendor and version the snapshot was taken from, `postgres.16`, at the
    /// schema's top level (schema_guard_tokio's mapping reads it); not written when unknown
    #[serde(skip_serializing_if = "String::is_empty")]
    pub source: String,
    pub database: Vec<Schema>,
}

impl LoadResult {
    pub(crate) async fn load(etl: &Etl, db_client: &mut Transaction<'_>, log: &Logger) -> Result<Self, String> {
        let mut lr = LoadResult::load_schema(etl, db_client).await?;
        // [mapping] the server's major version, as its source: postgres.16 - and 9.6's, from before
        // 10, as 9.6. [review 2026-11-18] current_setting(.., true) answers NULL rather than fail:
        // a failed statement would abort the transaction the snapshot reads in
        lr.source = match db_client.query_one("select current_setting('server_version_num', true)::int", &[]).await {
            Ok(r) => match r.get::<_, Option<i32>>(0) {
                Some(v) if v >= 100000 => format!("postgres.{}", v / 10000),
                Some(v) => format!("postgres.{}.{}", v / 10000, (v / 100) % 100),
                None => "postgres".to_string(),
            },
            Err(_) => "postgres".to_string(),
        };
        etl.extract(&mut lr, db_client, log).await?;
        Ok(lr)
    }

    /// The schema alone, no `--snapshot_data` extracted: [superset]'s bundle uses none
    pub(crate) async fn load_schema(etl: &Etl, db_client: &mut Transaction<'_>) -> Result<Self, String> {
        Self::load_schema_of(etl, db_client, None).await
    }

    /// [check] With `skip`, what two databases compare by: schemas and tables sorted by name,
    /// without the tables it names (`schema.table`)
    pub(crate) async fn load_schema_of(etl: &Etl, db_client: &mut Transaction<'_>, skip: Option<&[String]>) -> Result<Self, String> {
        let input = schema_guard_tokio::loader::load_info_schema(etl.db_name.as_str(), db_client).await?;
        let owners = schema_guard_tokio::loader::load_info_schema_owner(etl.db_name.as_str(), db_client).await?;

        let mut schemas = Vec::new();
        let mut input = input.into_iter().collect::<Vec<_>>();
        if skip.is_some() {
            input.sort_by(|a, b| a.0.cmp(&b.0));
        }
        for (schema, tables) in input {
            let mut tables = tables.values().cloned().collect::<Vec<PgTable>>();
            match skip {
                Some(names) => {
                    tables.retain(|t| !names.iter().any(|n| *n == format!("{}.{}", schema, t.table_name)));
                    tables.sort_by(|a, b| a.table_name.cmp(&b.table_name));
                }
                None => tables.sort_by_key(|a| a.sort_order),
            }
            let mut ytables = OrderedHashMap::new();
            for  table in &tables {
                let mut yt = Table {
                    // [sg-tokio] 2.6: no label admin - a table read from the database declares none
                    label_admin: String::new(),
                    // [sg-tokio] templating: this table is a concrete definition,
                    // not a template, and inherits from none
                    is_template: None,
                    use_templates: vec![],
                    table_name: table.table_name.clone(),
                    description: table.table_comment.clone().unwrap_or("".to_string()),
                    transaction: "".to_string(),
                    sql: "".to_string(),
                    constraint: "".to_string(),
                    columns: OrderedHashMap::new(),
                    triggers: OrderedHashMap::new(),
                    data_file: None,
                    owner: table.owner.clone().unwrap_or("".to_string()),
                    data: vec![],
                    grant: vec![],
                    // [security] what the database's registry says of it
                    security: table.security.clone(),
                };
                let mut columns = table.columns.values().cloned().collect::<Vec<PgColumnDfn>>();
                columns.sort_by_key(|a| a.sort_order);
                for c in columns {
                    // [rollout] its index, so a snapshot shows one added or dropped
                    let index = column_index(table, &c.column_name);
                    let yc = Column {
                        // [sg-tokio] 2.6: not an encrypted column - the database does not say so
                        encrypted: None,
                        // [sg-tokio] partitioning: the history table is not partitioned
                        partition_by: None,
                        name: c.column_name,
                        column_type: c.column_type.clone(),
                        default_value: c.column_default.clone(),
                        constraint: if !c.nullable || c.pk || c.fk.is_some() { Some(Constr {
                            primary_key: if c.pk { Some(true) } else { None },
                            nullable: c.nullable,
                            foreign_key: c.fk.clone()
                                .map( |f| ForeignKey{ references: f.0.clone(), sql: f.1.clone() })
                        }) }
                        else { None },
                        description: c.column_comment.clone().unwrap_or("".to_string()),
                        sql: "".to_string(),
                        index,
                    };
                    let _ = yt.columns.append(yc);
                }
                let _ = ytables.append(yt);
            }
            let ys = Schema {
                schema_name: schema.clone(),
                owner: match owners.get(&schema) {
                    None => "".to_string(),
                    Some((o, _)) => o.clone(),
                },
                tables: ytables,
                file: "".to_string(),
            };
            schemas.push(ys);
        }
        Ok(LoadResult { source: String::new(), database: schemas })
    }

    /// load impl
    #[inline]
    pub(crate) fn format(&self, yaml_format: bool) -> Result<String, String> {
        if yaml_format {
            to_yaml(self)
        } else {
            serde_json::to_string(self)
                .map_err(|e| tr!("log.json", err = e))
        }
    }

}
// LoadResult

/// [rollout] The index a column is in, as a schema file writes it: a column carries one, so
/// its unique index first - of the fewest columns - then by name - a unique index added shows whatever else the column
/// has; another index of a column with one is left out. Columns of one name make a composite
/// index, in the table's column order. The primary key's is the column's `primaryKey`. An
/// index's expression and WHERE are not read (the loader's); the collation is written when it
/// is not the column's own
fn column_index(table: &PgTable, column: &str) -> Option<Index> {
    let mut ix = table.indexes.values()
        .filter(|i| i.columns.iter().any(|c| c.column_name == column))
        .collect::<Vec<_>>();
    // the strictest first: a unique one, of the fewest columns
    ix.sort_by(|a, b| b.is_unique.cmp(&a.is_unique).then(a.columns.len().cmp(&b.columns.len())).then(a.index_name.cmp(&b.index_name)));
    let i = ix.first()?;
    let c = i.columns.iter().find(|c| c.column_name == column)?;
    let desc = c.order == "DESC";
    Some(Index {
        name: i.index_name.clone(),
        unique: i.is_unique.then_some(true),
        concurrently: None,
        using: if i.index_method == "btree" { String::new() } else { i.index_method.clone() },
        order: if desc { "DESC".to_string() } else { String::new() },
        // PostgreSQL's default: NULLS LAST ascending, FIRST descending
        nulls: match (desc, c.nulls.as_str()) {
            (false, "FIRST") | (true, "LAST") => c.nulls.clone(),
            _ => String::new(),
        },
        collate: if c.collation == "default" { String::new() } else { c.collation.clone() },
        sql: String::new(),
    })
}

// V1_1__sample_ddl.sql

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn v_test() {
        let test_ctx_dir = "./tests/test_scen/case1";
        assert!(!find_single_transaction(format!("{}/P1_1__data.sql", test_ctx_dir).as_str()));
        assert!(!find_single_transaction(format!("{}/V1_1__sample_ddl.sql", test_ctx_dir).as_str()));
        assert!(find_single_transaction(format!("{}/R1_1__data.sql", test_ctx_dir).as_str()));
    }

    /// [md5] the checksum sge_history keeps for a script: base64 of its MD5 digest,
    /// read BUFFER_SIZE bytes at a time. Pinned to Python's hashlib, so the MD5
    /// crate can change without every applied script reading as modified
    #[test]
    fn a_script_checksum_is_the_base64_md5_of_its_bytes() {
        let block: Vec<u8> = (0..=255u8).collect();
        for (data, want) in [
            (b"".to_vec(), "1B2M2Y8AsgTpgAmY7PhCfg=="),
            (b"select 1;\n".to_vec(), "BkL3/eWtxebpRk2UNMGIew=="),
            (block.repeat(8), "FXapTWyzNN0SbLHCfxng8g=="), // exactly two buffers
            (block.repeat(9), "E2ZUZ2tK7X7V3//4rVjvNg=="), // two and a part
        ] {
            assert_eq!(hash_md5(&mut data.as_slice()), want, "{} bytes", data.len());
        }
    }

    /// [yaml] a document as yaml-rust2 (schema_guard's own loader) reads it, as JSON
    fn json_of(y: &yaml_rust2::Yaml) -> serde_json::Value {
        use yaml_rust2::Yaml;
        match y {
            Yaml::Real(r) => serde_json::json!(r.parse::<f64>().unwrap()),
            Yaml::Integer(i) => serde_json::json!(i),
            Yaml::String(t) => serde_json::json!(t),
            Yaml::Boolean(b) => serde_json::json!(b),
            Yaml::Array(a) => serde_json::Value::Array(a.iter().map(json_of).collect()),
            Yaml::Hash(h) => serde_json::Value::Object(h.iter()
                .map(|(k, v)| (k.as_str().expect("a string key").to_string(), json_of(v))).collect()),
            Yaml::Null => serde_json::Value::Null,
            other => panic!("not a plain YAML value: {:?}", other),
        }
    }

    fn reads_back_as_its_json<T: Serialize>(value: &T) {
        let text = to_yaml(value).unwrap();
        let docs = yaml_rust2::YamlLoader::load_from_str(&text).unwrap_or_else(|e| panic!("{}\n{}", e, text));
        assert_eq!(docs.len(), 1, "{}", text);
        assert_eq!(json_of(&docs[0]), serde_json::to_value(value).unwrap(), "{}", text);
    }

    /// [yaml] the history listing says in YAML what it says in JSON, whatever the YAML
    /// library lays out: a version that looks like a number stays text, and so do
    /// "true", "null", a colon, quotes and a line break
    #[test]
    fn the_history_yaml_reads_back_as_its_json() {
        let on = chrono::TimeZone::with_ymd_and_hms(&Utc, 2026, 10, 20, 12, 30, 0).unwrap();
        let lv = |version: &str, tag: &str, by: &str, ok: bool| LogVer { ver: Version::parse("1.10.0").unwrap(),
            version: version.into(), successful: ok, script_tag: tag.into(), executed_by: by.into(), executed_on: on };
        let mut catalogs = HashMap::new();
        catalogs.insert("orders".to_string(), lv("1.10", "true", "null", true));
        catalogs.insert("billing: eu".to_string(), lv("2", "it's \"quoted\"", "line\nbreak", false));
        let mut targets: SortedStatementLog = HashMap::new();
        targets.insert("prod".to_string(), catalogs);
        targets.insert("".to_string(), HashMap::new());
        reads_back_as_its_json(&targets);
    }

    /// [yaml] a snapshot (`info`) says in YAML what it says in JSON, and is still a
    /// schema file schema_guard loads
    #[test]
    fn a_snapshot_yaml_reads_back_as_its_json() {
        let src = "database:\n  - schema: public\n    tables:\n      - table:\n          tableName: orders\n\
            \x20         description: \"orders: open, 1.10 and true\"\n          columns:\n\
            \x20           - column:\n                name: id\n                type: bigint\n\
            \x20               constraint:\n                  primaryKey: true\n\
            \x20           - column:\n                name: note\n                type: varchar(100)\n";
        let y = yaml_rust2::YamlLoader::load_from_str(src).unwrap().remove(0);
        let lr = LoadResult { source: String::new(), database: schema_guard_tokio::parse_yaml_schema(y, "S1__snap.yaml").unwrap().list };
        reads_back_as_its_json(&lr);
        let again = yaml_rust2::YamlLoader::load_from_str(&lr.format(true).unwrap()).unwrap().remove(0);
        let back = schema_guard_tokio::parse_yaml_schema(again, "S1__snap.yaml").unwrap();
        // the tables as they were; the schema's empty owner is schema_guard's to fill in
        let tables = |v: serde_json::Value| v[0]["tables"].clone();
        assert_eq!(tables(serde_json::to_value(&back.list).unwrap()), tables(serde_json::to_value(&lr.database).unwrap()));
        assert_eq!(LoadResult { source: String::new(), database: vec![] }.format(false).unwrap(), "{\"database\":[]}");
        // [mapping] a snapshot's source, first at its top level
        assert_eq!(LoadResult { source: "postgres.16".into(), database: vec![] }.format(false).unwrap(),
                   "{\"source\":\"postgres.16\",\"database\":[]}");
    }

    fn log() -> Logger {
        Logger::root(slog::Discard, o!())
    }

    /// a scratch directory of the test's own, with `/` at the end as source_dir has it
    fn scratch(name: &str) -> String {
        let d = std::env::temp_dir().join(format!("sge-log-test-{}-{}", name, std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        format!("{}/", d.display())
    }

    /// [date] the history's executed_on reads back as it was written
    #[test]
    fn a_history_date_reads_back() {
        let on = chrono::TimeZone::with_ymd_and_hms(&Utc, 2026, 10, 20, 12, 30, 5).unwrap();
        let mut text = Vec::new();
        my_date_format::serialize(&on, &mut serde_json::Serializer::new(&mut text)).unwrap();
        assert_eq!(text, b"\"2026-10-20 12:30:05\"");
        let de = |s: &str| my_date_format::deserialize(&mut serde_json::Deserializer::from_str(s));
        assert_eq!(de("\"2026-10-20 12:30:05\"").unwrap(), on);
        assert!(de("\"20 Oct 2026\"").is_err());
    }

    /// [dry] `prepare` writes what it would run: to the log, or appended to dry_run_to
    #[test]
    fn a_dry_run_appends_what_it_would_run() {
        let d = scratch("dry");
        let plan = format!("{}plan.sql", d);
        assert_eq!(StatementLog::dry_store(None, "select 1;".into(), &log()), Ok(0));
        assert_eq!(StatementLog::dry_store(None, "".into(), &log()), Ok(0));
        StatementLog::dry_store(Some(plan.clone()), "select 1;\n".into(), &log()).unwrap();
        ConfigMap::of(&[("dry_run_to", &plan)]).dry_run(vec!["select 2;".into(), "\n".into()]).unwrap();
        assert_eq!(fs::read_to_string(&plan).unwrap(), "select 1;\nselect 2;\n");
        let e = StatementLog::dry_store(Some(d.clone()), "x".into(), &log()).unwrap_err();
        assert!(e.starts_with("SGE-E309 "), "a directory is no file to append to: {}", e);
        let _ = fs::remove_dir_all(d);
    }

    /// [dry] a dry run's deploy writes the script it would run, and runs nothing
    #[tokio::test]
    async fn a_dry_run_deploy_writes_the_script_it_would_run() {
        let d = scratch("drydeploy");
        fs::write(format!("{}V1__a.sql", d), "select 1;").unwrap();
        let plan = format!("{}plan.sql", d);
        let c = ConfigMap::of(&[("source_dir", &d), ("dry_run", "true"), ("dry_run_to", &plan)]);
        let sl = StatementLog::new(&c).instance('V', "1", &d, &"V1__a.sql".into());
        assert_eq!(sl.deploy(&LogSchemaType::new(), &c, None, &mut None, true, &log()).await, Ok(0));
        assert_eq!(fs::read_to_string(&plan).unwrap(), format!("\\i [{}]V1__a.sql \n", d));
        let _ = fs::remove_dir_all(d);
    }

    /// [checksum] a version script that changed since it ran is refused with
    /// checksum=true and passed over without; one unchanged is not run again
    #[tokio::test]
    async fn a_changed_version_script_is_refused_only_with_checksum_on() {
        let d = scratch("checksum");
        fs::write(format!("{}V1__a.sql", d), "select 1;").unwrap();
        let off = ConfigMap::of(&[("source_dir", &d)]);
        let on = ConfigMap::of(&[("source_dir", &d), ("checksum", "true")]);
        let sl = StatementLog::new(&off).instance('V', "1", &d, &"V1__a.sql".into());
        assert_eq!(sl.size, 9);
        let mut logs = LogSchemaType::new();
        logs.insert("V1".into(), ("V1__a.sql".into(), sl.checksum.clone()));
        assert_eq!(sl.deploy(&logs, &on, None, &mut None, true, &log()).await, Ok(0), "unchanged: not run");
        logs.insert("V1".into(), ("V1__a.sql".into(), "another".into()));
        assert_eq!(sl.deploy(&logs, &off, None, &mut None, true, &log()).await, Ok(0), "changed, checksum off");
        let e = sl.deploy(&logs, &on, None, &mut None, true, &log()).await.unwrap_err();
        assert!(e.starts_with("SGE-E305 "), "{}", e);
        let _ = fs::remove_dir_all(d);
    }

    /// [psql] a script psql cannot run - no server to reach - is logged; with no
    /// history transaction there is nothing to record it in
    #[tokio::test]
    async fn a_script_psql_cannot_run_is_logged() {
        let d = scratch("psql");
        fs::write(format!("{}V1__a.sql", d), "select 1;").unwrap();
        let c = ConfigMap::of(&[("source_dir", &d), ("db_host", "127.0.0.1"), ("db_port", "1"),
            ("db_name", "none"), ("db_user", "nobody"), ("db_password", "x"), ("db_sslmode", "disable"),
            ("version_transaction", "single")]);
        let sl = StatementLog::new(&c).instance('V', "1", &d, &"V1__a.sql".into());
        assert_eq!(sl.deploy(&LogSchemaType::new(), &c, None, &mut None, true, &log()).await, Ok(0));
        assert_eq!(sl.persist_into(Some("e".into()), None).await, Ok(0));
        let _ = fs::remove_dir_all(d);
    }

    /// [tx] the `--single-transaction=` comment a script may open with: read up to
    /// the first SQL line; a value that is not `false`, or none, means true
    #[test]
    fn the_single_transaction_comment_is_read_from_the_head_of_a_script() {
        let d = scratch("single");
        let single = |name: &str, body: &[u8]| {
            let f = format!("{}{}", d, name);
            fs::write(&f, body).unwrap();
            find_single_transaction(&f)
        };
        assert!(!single("end.sql", b"-- --single-transaction=false\nselect 1;\n"));
        assert!(!single("mid.sql", b"-- --single-transaction=false, for the copy below\nselect 1;\n"));
        assert!(single("short.sql", b"-- --single-transaction=no\nselect 1;\n"));
        assert!(single("sql.sql", b"select id from some_long_table_name;\n"));
        assert!(single("binary.sql", b"-- a header comment line\n\xff\xfe not text\n"));
        assert!(single("none.sql", b""));
        assert!(find_single_transaction(&format!("{}missing.sql", d)));
        let _ = fs::remove_dir_all(d);
    }

    /// a history message is cut to the column's width
    #[test]
    fn a_message_is_cut_to_its_column() {
        assert_eq!(tlim("abcdef", 3), "abc");
        assert_eq!(tlim("ab", 3), "ab");
        assert_eq!(trim_output(b" ^\nERROR: x\n ".as_ref()), "ERROR: x");
    }

    /// [md5] a script that cannot be read has no checksum, rather than a wrong one
    #[test]
    fn an_unreadable_script_has_no_checksum() {
        struct Broken;
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("broken"))
            }
        }
        assert_eq!(hash_md5(&mut Broken), "");
    }
}
