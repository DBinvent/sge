#!/usr/bin/env bash
# Copyright (c) 2024 Vladimir Krinitsyn (DBinvent.com)
#
# sge end to end: the built binaries - sge, sge-sqlite, sge-mysql - as a user runs them, on real
# databases in Docker. GitHub Actions runs it (.github/workflows/e2e.yml) with the binaries built
# for line coverage; by hand, from the repository root: `cargo build --bins --features sqlite,mysql`, then e2e/run.sh
# (Docker, and the psql, pg_dump, sqlite3 and mysql clients). E2E_KEEP=1 leaves the containers.
#
# ## What is asserted
#
# E1 every example (examples/*/test.sh, as ./test.sh runs one): migrate, snapshot and pg_dump on
#    a fresh PostgreSQL (PG_VERSION, 14 as test.sh), the YAML and the SQL as expected
# E2 docs/: Alise's and John's schema files each add one column to S1_0__schema.yaml; merged as
#    text (git merge-file) they do not conflict, and sge applies the merge: both columns
# Y1 on a YT Cluster of three nodes (the published dbinvent/yt): with `yt_cluster = true` sge
#    reads each node's `C sg_migration` row and applies a schema by it, a node at a time - a
#    column narrowed under `with_size_cut`; a standalone PostgreSQL, no such row, keeps it: its
#    narrowing refused (SG-E044)
# Y2 sge's history on every node, and every node's snapshot the same
# D1 `sge diff` of two snapshots: a type narrowed is incompatible; a column added nullable is
#    compatible, the column listed as added; each with the snapshots' marks (the roll's V2_1, V3_1
#    beside S2, S3: a mark names a V or R script)
# S1 sge-sqlite: --plan names the files, the run applies a schema and a script, a second run
#    and its plan have nothing to do, --snapshot writes the schema
# M1 sge-mysql: the same on MySQL
set -uo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
BIN="${SGE_BIN_DIR:-$ROOT/target/debug}"
WORK="${E2E_WORK:-$(mktemp -d /tmp/sge-e2e.XXXXXX)}"
PG_VERSION="${PG_VERSION:-14}"
PGP=5444      # the examples' PostgreSQL, as ./test.sh
SAP=5445      # the standalone one of Y1
MYP=3307
mkdir -p "$WORK"

PASS=0; FAIL=0
ok() { PASS=$((PASS + 1)); echo "  ok   $*"; }
bad() { FAIL=$((FAIL + 1)); echo "  FAIL $*"; }
check() { if [ "$2" = "$3" ]; then ok "$1"; else bad "$1: expected [$2], got [$3]"; fi; }
# COMPOSE: the compose command, `docker compose` when unset (a standalone docker-compose binary
# where the Docker CLI has no compose plugin)
dc() { ${COMPOSE:-docker compose} -f "$HERE/compose.yml" -p sgee2e "$@"; }
finish() {
	if [ "$FAIL" -gt 0 ]; then for f in "$WORK"/*.log; do [ -f "$f" ] && { echo "-- $f (tail)"; tail -30 "$f"; }; done; fi
	[ "${E2E_KEEP:-}" = 1 ] && return
	docker rm -f sge-e2e-pg sge-e2e-sa sge-e2e-my >/dev/null 2>&1
	dc down -v >/dev/null 2>&1
	rm -f "$ROOT/sge.e2e-link"
}
trap finish EXIT
summary() { echo "== e2e: $PASS passed, $FAIL failed"; [ "$FAIL" = 0 ]; exit $?; }
pg_up() { # pg_up <name> <port>: a fresh PostgreSQL $PG_VERSION, password pwd, answering
	docker rm -f "$1" >/dev/null 2>&1
	docker run -d --name "$1" -p "$2:5432" -e POSTGRES_PASSWORD=pwd "postgres:$PG_VERSION" >/dev/null || return 1
	for _ in $(seq 1 60); do
		PGPASSWORD=pwd psql -h localhost -p "$2" -U postgres -tAqc 'select 1' >/dev/null 2>&1 && return 0
		sleep 1
	done
	return 1
}
psqlq() { PGPASSWORD="$1" psql -h localhost -p "$2" -U postgres -d postgres -tAq -c "$3" 2>/dev/null; }

echo "== sge e2e: $("$BIN/sge" -V 2>&1 | head -1), work in $WORK"

# ── E1 the examples ─────────────────────────────────────────────────────────
# each example's test.sh calls ../../sge: the binary built here, as ./test.sh links it
if [ ! -e "$ROOT/sge" ]; then ln -s "$BIN/sge" "$ROOT/sge" && touch "$ROOT/sge.e2e-link"; fi
for t in "$ROOT"/examples/*/test.sh; do
	ex="$(basename "$(dirname "$t")")"
	if ! pg_up sge-e2e-pg "$PGP"; then bad "E1 $ex: PostgreSQL $PG_VERSION did not start"; continue; fi
	if PGPASSWORD=pwd "$t" "$PGP" >"$WORK/example-$ex.log" 2>&1; then ok "E1 examples/$ex"
	else bad "E1 examples/$ex: $(tail -3 "$WORK/example-$ex.log" | tr '\n' ' ')"; fi
done

# ── E2 docs/: two developers' changes to one schema ─────────────────────────
D="$WORK/docs"; mkdir -p "$D/yaml"
for f in alise john; do
	check "E2 docs/ S1_0__schema_$f.yaml adds one column to S1_0__schema.yaml" "1" \
		"$(diff "$ROOT/docs/S1_0__schema.yaml" "$ROOT/docs/S1_0__schema_$f.yaml" | grep -cE '^> +name: ')"
done
cp "$ROOT/docs/S1_0__schema_alise.yaml" "$D/yaml/S1_0__schema.yaml"
if git merge-file -q "$D/yaml/S1_0__schema.yaml" "$ROOT/docs/S1_0__schema.yaml" "$ROOT/docs/S1_0__schema_john.yaml"; then
	ok "E2 docs/ the two merge as text (a three-way merge, as git's), no conflict"
else bad "E2 docs/ the two changes conflict when merged"; fi
if pg_up sge-e2e-pg "$PGP"; then
	printf 'db_host=localhost\ndb_port=%s\ndb_user=postgres\ndb_name=postgres\ndb_password=pwd\n' "$PGP" > "$D/db.cfg"
	"$BIN/sge" -c "$D/db.cfg" --source_dir="$D/yaml" migrate >"$WORK/docs.log" 2>&1 \
		|| bad "E2 docs/ the merged schema did not apply: $(tail -2 "$WORK/docs.log" | tr '\n' ' ')"
	check "E2 docs/ sge made test_table with both developers' columns" "id,name,tr,code" \
		"$(psqlq pwd "$PGP" "select string_agg(column_name, ',' order by ordinal_position) from information_schema.columns where table_schema='test_schema' and table_name='test_table'")"
else bad "E2 docs/: PostgreSQL $PG_VERSION did not start"; fi
docker rm -f sge-e2e-pg >/dev/null 2>&1
[ -f "$ROOT/sge.e2e-link" ] && rm -f "$ROOT/sge" "$ROOT/sge.e2e-link"

# ── Y1 a YT Cluster ─────────────────────────────────────────────────────────
dc up -d --quiet-pull || { bad "Y1 docker compose up"; summary; }
NODES=(5441 5442 5443)
for p in "${NODES[@]}"; do
	for _ in $(seq 1 120); do [ "$(psqlq e2e "$p" "select count(*) from public.yt_config where module='C' and name='cluster'")" = 1 ] && break; sleep 2; done
done
lead=""
for _ in $(seq 1 60); do
	for p in "${NODES[@]}"; do case "$(psqlq e2e "$p" "select value from json_to_recordset(yt_info('o')::json) as r(name text, value text) where name='cluster'")" in
		*Leader) lead=$p ;; esac; done
	[ -n "$lead" ] && break; sleep 3
done
[ -n "$lead" ] && ok "Y1 the cluster is up: the node on $lead leads" || bad "Y1 no leader among the cluster's nodes"
# the cluster's SchemaGuard options: each node's own row (the config table's trigger off - the
# same row on every node, no cluster write needed for it)
for p in "${NODES[@]}"; do
	psqlq e2e "$p" "begin; alter table public.yt_config disable trigger user;
		delete from public.yt_config where module='C' and name='sg_migration';
		insert into public.yt_config (name, module, value) values ('sg_migration', 'C', 'with_size_cut');
		alter table public.yt_config enable trigger user; commit;" >/dev/null
done
pg_up sge-e2e-sa "$SAP" || bad "Y1 the standalone PostgreSQL did not start"
cfg() { # cfg <port> <password> [yt]: sge's config file for that database
	local f="$WORK/db-$1.cfg"
	printf 'db_host=localhost\ndb_port=%s\ndb_user=postgres\ndb_name=postgres\ndb_password=%s\n' "$1" "$2" > "$f"
	[ -z "${3:-}" ] || echo "yt_cluster=true" >> "$f"
}
for p in "${NODES[@]}"; do cfg "$p" e2e yt; done
cfg "$SAP" pwd
len() { psqlq "$1" "$2" "select character_maximum_length from information_schema.columns where table_schema='public' and table_name='t' and column_name='name'"; }
snap() { # snap <port> <file>
	"$BIN/sge" -c "$WORK/db-$1.cfg" --snapshot_to="$2" snapshot >>"$WORK/roll.log" 2>&1
}
mkdir -p "$WORK/roll"
for v in 1 2 3; do
	cp "$HERE/roll/S${v}__t.yaml" "$WORK/roll/"
	# its V script, beside S2 and S3: the version the snapshot's mark carries (D1)
	for f in "$HERE/roll/V${v}"_*__*.sql; do [ -f "$f" ] && cp "$f" "$WORK/roll/"; done
	# a node at a time, as YT Cluster's roll runs it: an ordinary sge run on each node's database
	for p in "${NODES[@]}"; do
		"$BIN/sge" -c "$WORK/db-$p.cfg" --source_dir="$WORK/roll" migrate >>"$WORK/roll.log" 2>&1 \
			|| bad "Y1 S$v on the node on $p: $(tail -2 "$WORK/roll.log" | tr '\n' ' ')"
	done
	# the standalone PostgreSQL, SchemaGuard's defaults (no with_size_cut): S1 applies, S2's
	# narrowing is refused (SG-E044) - and every later run while S2 is still to apply
	if "$BIN/sge" -c "$WORK/db-$SAP.cfg" --source_dir="$WORK/roll" migrate >"$WORK/sa-$v.log" 2>&1; then
		[ "$v" = 1 ] && ok "Y1 S1 on the standalone PostgreSQL" \
			|| bad "Y1 S$v on the standalone PostgreSQL applied: its narrowing should have been refused"
	elif [ "$v" != 1 ] && grep -q 'SG-E044' "$WORK/sa-$v.log"; then
		ok "Y1 S$v on the standalone PostgreSQL refused: no with_size_cut there (SG-E044)"
	else bad "Y1 S$v on the standalone PostgreSQL: $(tail -2 "$WORK/sa-$v.log" | tr '\n' ' ')"; fi
	cat "$WORK/sa-$v.log" >> "$WORK/roll.log"
	snap 5441 "$WORK/snap$v.yaml" || bad "Y1 the snapshot after S$v"
done
for p in "${NODES[@]}"; do check "Y1 with_size_cut, the node on $p narrowed t.name to 10" "10" "$(len e2e "$p")"; done
check "Y1 the standalone PostgreSQL, SchemaGuard's defaults, kept t.name at 20" "20" "$(len pwd "$SAP")"

# ── Y2 history, and one schema on every node ────────────────────────────────
for p in "${NODES[@]}"; do
	check "Y2 sge's history on the node on $p holds S1, S2, S3" "3" \
		"$(psqlq e2e "$p" "select count(distinct source) from sge_history where source like '%S_\_\_t.yaml' and ok")"
done
for p in 5442 5443; do
	snap "$p" "$WORK/snap-$p.yaml"
	check "Y2 the node on $p has the first node's schema" "$(grep -v '^#' "$WORK/snap3.yaml" | md5sum)" "$(grep -v '^#' "$WORK/snap-$p.yaml" | md5sum)"
done

# ── D1 sge diff ─────────────────────────────────────────────────────────────
d() { "$BIN/sge" --diff_before="$1" --diff_after="$2" diff 2>>"$WORK/diff.log"; }
o="$(d "$WORK/snap1.yaml" "$WORK/snap2.yaml")"
grep -q '^compatible: false' <<< "$o" && ok "D1 a type narrowed is incompatible" || bad "D1 S1 to S2: $(head -5 <<< "$o" | tr '\n' ' ')"
grep -A3 '^incompatible:' <<< "$o" | grep -q 'name' && ok "D1 ...the narrowed column named" || bad "D1 the incompatible lines name no column t.name"
o="$(d "$WORK/snap2.yaml" "$WORK/snap3.yaml")"
grep -q '^compatible: true' <<< "$o" && ok "D1 a column added nullable is compatible" || bad "D1 S2 to S3: $(head -5 <<< "$o" | tr '\n' ' ')"
grep -A8 '^added:' <<< "$o" | grep -q 'note' && ok "D1 ...the column listed as added" || bad "D1 note is not listed under added"
grep -q '^from:' <<< "$o" && grep -q '^to:' <<< "$o" && ok "D1 ...the diff file carries the marks, from and to" || bad "D1 no from/to marks"
"$BIN/sge" --diff_before="$WORK/snap1.yaml" diff >/dev/null 2>&1 && bad "D1 a diff without --diff_after ran" || ok "D1 a diff without --diff_after is refused"

# ── S1 sge-sqlite ───────────────────────────────────────────────────────────
xdb_case() { # xdb_case <tag> <bin> <database> <count of users' rows: command>
	local tag="$1" b="$2" db="$3"; shift 3
	local o
	o="$("$b" "$db" "$HERE/xdb" --plan 2>&1)"
	grep -q 'S1__a.yaml' <<< "$o" && grep -q 'V1_1__data.sql' <<< "$o" && ok "$tag --plan names the schema and the script" \
		|| bad "$tag --plan: $(tr '\n' ' ' <<< "$o")"
	"$b" "$db" "$HERE/xdb" >"$WORK/$tag.log" 2>&1 && ok "$tag the run applied" || bad "$tag the run: $(tail -3 "$WORK/$tag.log" | tr '\n' ' ')"
	check "$tag the script's row is there" "1" "$("$@")"
	"$b" "$db" "$HERE/xdb" >>"$WORK/$tag.log" 2>&1 || bad "$tag a second run failed"
	check "$tag ...a second run applies nothing again" "1" "$("$@")"
	o="$("$b" "$db" "$HERE/xdb" --plan 2>&1)"
	grep -q 'S1__a.yaml\|V1_1__data.sql' <<< "$o" && bad "$tag the plan after the run still names a file: $(tr '\n' ' ' <<< "$o")" \
		|| ok "$tag ...and its plan names none"
	"$b" "$db" --snapshot "$WORK/$tag-snap.yaml" >>"$WORK/$tag.log" 2>&1
	grep -q 'tableName: users' "$WORK/$tag-snap.yaml" 2>/dev/null && ok "$tag --snapshot writes the schema" \
		|| bad "$tag --snapshot: $(head -3 "$WORK/$tag-snap.yaml" 2>/dev/null | tr '\n' ' ')"
}
xdb_case S1 "$BIN/sge-sqlite" "$WORK/app.db" sqlite3 "$WORK/app.db" "select count(*) from users"

# ── M1 sge-mysql ────────────────────────────────────────────────────────────
docker rm -f sge-e2e-my >/dev/null 2>&1
docker run -d --name sge-e2e-my -p "$MYP:3306" -e MYSQL_ROOT_PASSWORD=pwd -e MYSQL_DATABASE=app "${MYSQL_IMAGE:-mysql:8.4}" >/dev/null
for _ in $(seq 1 90); do mysql -h 127.0.0.1 -P "$MYP" -uroot -ppwd -e 'select 1' app >/dev/null 2>&1 && break; sleep 2; done
xdb_case M1 "$BIN/sge-mysql" "mysql://root:pwd@127.0.0.1:$MYP/app" mysql -h 127.0.0.1 -P "$MYP" -uroot -ppwd -NB -e "select count(*) from users" app
summary
