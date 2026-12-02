#!/bin/bash
set -Eeu

SCRIPT_DIR=$(dirname $(realpath "$0"))
cd $SCRIPT_DIR
source ../../bashsrc

step 1

echo "Deploying version 1:> sge -c test.cfg --target=1 migrate; with params:"
cat test.cfg
../../sge -c test.cfg --target=1 --db_port $1 migrate

# Comparison

echo
echo "Dumping schema version 1 in YAML format:> sge -c test.cfg snapshot"
../../sge -c test.cfg --db_port $1 --snapshot_to=test1_result.out.yaml snapshot

echo "Comparing YAML files: diff output vs expected"
diff -B test1_result.yaml test1_result.out.yaml

echo
echo "Dumping schema version 1 in SQL format:>  pg_dump -s -h "
pg_dump -s -h localhost -p $1 -U postgres | grep -Ev "\-\-|SET|COMMENT ON|pg_catalog.set_config|^\\\\(un)?restrict " > test1_result.out.sql

echo "Comparing SQL files: diff output vs expected"
diff -B test1_result.sql test1_result.out.sql

step 2

echo "Deploying version 2:> sge -c test.cfg  --target=2 migrate; with params:"
cat test.cfg
../../sge -c test.cfg --db_port $1 --target=2 migrate

# Comparison

echo
echo "Dumping schema version 2 in YAML format:> sge -c test.cfg snapshot"
../../sge -c test.cfg --db_port $1 --snapshot_to=test2_result.out.yaml snapshot

echo "Comparing YAML files: diff output vs expected"
diff -B test2_result.yaml test2_result.out.yaml

echo
echo "Dumping schema version 2 in SQL format:>  pg_dump -s -h "
pg_dump -s -h localhost -p $1 -U postgres | grep -Ev "\-\-|SET|COMMENT ON|pg_catalog.set_config|^\\\\(un)?restrict " > test2_result.out.sql

echo "Comparing SQL files: diff output vs expected"
diff -B test2_result.sql test2_result.out.sql


echo