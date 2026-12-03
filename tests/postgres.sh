#!/bin/bash
if [ $# -lt 3 ]; then
  echo "Run a fresh instance of Postgres on port. Script params: "
  echo " 1: start | stop"
  echo " 2: working dir for postgres DB (like 'data')"
  echo " 3: port to bind and appending working folder name (like 5434)"
  echo " 4: optional version of postgres (default 12)"
  echo " 5: optional user password"
  exit 1
fi

set -e

case $1 in
"start")

pver=$4
if [ $# -lt 4 ]; then
  pver=12 # default postgres version is 12
fi

wd=$2/$3
mkdir -p $wd
# the packaged place first: a `find` over /usr takes minutes on a cold CI runner's disk
pdir=/usr/lib/postgresql/$pver/bin
if [ ! -x "$pdir/initdb" ]; then
  pdir=$(dirname "$(find /usr  -type f -executable -name initdb | grep $pver | head -n 1)")
fi
echo "Working dir for this DB.v$pver instance set to $wd Postgres$pver bin folder is $pdir"
# find a initdb
cd "$pdir" || exit 1
# run if not
if [ ! -f "$wd/PG_VERSION" ]; then
  ./initdb "$wd"
fi

if [ ! -f "$wd/pg_hba.conf" ]; then
 echo "local all all trust" > "$wd/pg_hba.conf"
fi

if [ ! -f "$wd/postmaster.pid" ]; then
  echo "Starting Postgres$pver on port $3. use '$0 stop $2 $3 && rm -rf $wd' to stop and clean it."
  # its output to a log of its own: the caller reads this script's output to its end,
  # which a server still holding it would never give
  ./postgres -p "$3" --hba_file="$wd/pg_hba.conf" -k "$wd" -D "$wd" > "$wd/postgres.log" 2>&1 &
fi
# until it answers, not a fixed sleep: a cold machine's first start takes longer
for _ in $(seq 1 60); do
  ./pg_isready -q -p "$3" -h "$wd" && break
  sleep 1
done
./pg_isready -q -p "$3" -h "$wd" || { echo "Postgres$pver on port $3 did not start: $(tail -5 "$wd/postgres.log" 2>/dev/null)"; exit 1; }

if [ $# -eq 5 ]; then
  # the superuser initdb named after the OS user: $USER, else $LOGNAME, else `id -un` - as the
  # tests' os_user(). cron sets no $USER: `ALTER USER  WITH` failed every integration test there
  su_name="${USER:-${LOGNAME:-$(id -un)}}"
  psql -p $3 -h $wd -c "ALTER USER \"$su_name\" WITH PASSWORD '$5'" postgres
fi

;;

"stop")
wd=$2/$3
if [ -f "$wd/postmaster.pid" ]; then
# shellcheck disable=SC2046
 kill $(head -n 1 $wd/postmaster.pid)
else
 echo "no pid [$wd/postmaster.pid] to stop postgres"
fi
;;
esac