#!/bin/bash
set -Eeu

SCRIPT_DIR=$(dirname $(realpath "$0"))
cd $SCRIPT_DIR

url=postgresql://postgres:pwd@localhost:$1/postgres

echo "Deploying history table:> sge --db_url=$url prepare"
../../sge --db_url=$url prepare

echo
echo "Dumping schema in SQL format:> pg_dump -s -h "
pg_dump -s -h localhost -p $1 -U postgres | grep -Ev "\-\-|SET|COMMENT ON|pg_catalog.set_config|^\\\\(un)?restrict " > test_result.out.sql

echo "Comparing: diff output vs expected"
diff -B test_result.sql test_result.out.sql

step 1 || true

echo