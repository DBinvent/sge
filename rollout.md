# Change request: a schema rollout across nodes

sge's TODO item 00 (owner, 2026-12-01), after Monty: a cluster node whose schema differs from
its source in a backward-compatible way does not fail -

1. a new column from the source is ignored (it may come by its default on insert) until the sge
   action has completed on that node;
2. the changes analysed for backward compatibility first;
3. nodes switched to spare while their schema rolls out.

Designed 2026-12-01 with the owner's answers (below); built in sge 2.6.0 and YT Cluster (2026-12-02). One document for the
whole change, a part per project; YT Cluster's own notes link here.

## Today

- **A roll on YT Cluster:** an operator's row in the history table starts it; each node applies the
  version with an ordinary sge run on its own database, one node at a time - its origin first,
  the leader last - and the first failure halts it everywhere. Nodes serve traffic while it rolls;
  none changes its role. An all-at-once mode runs every node together.
- **On a cluster, sge applies a YAML schema** under the cluster's SchemaGuard options (a missing
  column added, an existing one left but for a widening, a NOT NULL the YAML lacks dropped); a
  drop is an explicit `V` SQL script (expand / contract). sge versions a schema: `V` scripts by
  version, `R` scripts - SQL too - by the git tag they carry.
- **Writes are synchronous party commits, and a member never drops a column it does not have**
  (YT Cluster, decided 2026-10-12): once a node has a new column, a write there names it, members
  without it refuse, and the write fails on every node until the roll is done; writes on nodes not
  yet migrated reach the migrated ones (the DEFAULT fills). Today's remedy: pause writes to the
  changing table for the roll, or retry.
- **Nothing classifies a change as backward compatible.** sge's `--plan` lists statements without a
  verdict, and in a dry run a `V` or `R` script shows as its name only - what SQL changes is known
  after it runs. The cluster's checks compare every node's plan, its `sge snapshot` (names, types,
  defaults, keys) or its `pg_dump --schema-only`; its schema gate keeps a table out of the data
  compare while its columns differ (comparing schemas with diff-doc-rs).
- **Spare** is a YT membership state: outside the quorum, never a candidate or writer, still taking
  replication. A follower becomes spare by a pause the leader grants, refused below quorum
  unless forced. The roll does not use it.

## Decided

| # | question | the owner's answer (2026-12-01) |
|---|---|---|
| 1 | Writes: one node or any? | any node writes (YT Cluster's own design) - a new column reaches members without it |
| 2 | How is compatibility judged? | not from a script - sge takes scripts of any type: from the schema a migration leaves, diffed with the schema before |
| 3 | Where does the diff come from? | a diff on the roll's row (from a CI, tested on staging) first; else one kept from past rolls; else a **trial**: the migration on a node made spare, its schema diffed with a peer's |
| 4 | The diff file | a YAML diff by **diff-doc-rs** of the schema dump before and after, marked with the versions (V version, R tag) or the recent history records for V and R |
| 5 | Which node is the trial? | a follower, never the leader: the origin when it is one, else a follower that answers; no leadership change |
| 6 | Which nodes go spare? | the trial node only; the others migrate while serving, as today |
| 7 | A compatible verdict | the roll goes on in turn; a member not yet migrated drops the columns the diff names as new - **only when the row holds the column's default or NULL**; a write setting anything else is refused until the roll is done, so nodes never differ (expand, then use) |
| 8 | An incompatible verdict | refused unless forced; forced, the roll runs **all at once with writes to the changed tables paused** |
| 9 | No node can be spared (quorum) and no diff | as an incompatible roll: refused unless forced; forced pauses the cluster - fine on two or three nodes, four or five can spare one. The refusal recommends testing on staging and providing a schema diff file |
| 10 | Where it is kept | this one document, a part per project |

## The roll, as designed

```text
a roll from (V, R tag) to (V', R tag')
  diff  <- the row's diff file, else a kept one for that pair, else:
           trial: a follower paused to spare (refused below quorum: see 9)
                  sge applies the version there; its schema dump, diffed with a peer's (diff-doc-rs)
                  kept for the pair; the node rejoins
  verdict by the compatibility rules (below), over the diff's operations
  compatible    -> in turn, as today; members drop a new column at its default (7)
  incompatible  -> refused, with what is incompatible and the staging advice; with force:
                   all at once, writes to the changed tables paused, then resumed (8)
```

The compatibility rules (YT Cluster's, as its operators read them): compatible - an added
nullable or defaulted column, an added table, index or view, a widened type, an added optional
function parameter; not - a dropped or renamed column or table, NOT NULL without a default, a
narrowed type, a constraint tightened against existing rows, a function's signature changed in
place. Read over the diff's operations: an inserted column - compatible when nullable or
defaulted; a deleted column - not; a type updated - compatible when it widens.

## The parts

**sge** (this project):

- `sge snapshot` deepened, in YAML: columns with nullability and defaults, constraints, indexes -
  a structured dump the diff can be taken of; for standalone users too.
- The diff file: diff-doc-rs over two snapshots, marked with (V version, R tag) or the recent
  history records; written by a CI against its staging database, and by the cluster's trial.
- The verdict over a diff file, by the rules above: compatible, or the list of what is not.

**YT Cluster** (its own notes link here):

- The roll: the diff found or the trial run (a follower to spare and back, its dump kept by
  version pair); the verdict before any other node changes; refused, or forced to all at once
  with writes paused.
- Its apply: a member not yet migrated drops a column the roll's diff names as new when the row
  holds its default or NULL, while that roll is open; otherwise as today.

**Its tests** (YT Cluster's topology suite): a compatible roll under writes (inserts leaving the
new column alone commit on every node, one setting it is refused until the roll ends); an
incompatible roll refused, and forced; a trial on a spare follower; a two-node cluster with no
diff refused.

diff-doc-rs is used as it is.

## Built in sge (2.6.0, 2026-12-01, published 2026-12-02)

- **The snapshot** (`sge snapshot`, and `snapshot_text` YT Cluster's checks call) writes each
  column's index - a schema file still: a column carries one, its strictest unique one (of the
  fewest columns) first, columns of one name a composite index. A YAML snapshot starts with its
  mark, a comment - a schema file has no key for it: `# sge-mark: {"version":"1.4","tag":"v1.4"}`,
  the last V version applied and the tag the R scripts last ran with, from sge's history where
  the run writes it (the log database of a primary one), for the run's target; no history, no
  mark; a history not read is logged and the snapshot written all the same.
- **`sge diff --diff_before=<file> --diff_after=<file>`** writes the diff file on standard output:
  `from` and `to` (the marks), `compatible`, `incompatible` (a line each, in sge's language),
  `added` (the columns added to tables there before: schema, table, column, default, nullable)
  and `patch` - diff-doc-rs's hunks of the snapshot before, read by name (schema, `tables`,
  table, `columns`, column), to the one after: the one before and the patch make the one after.
- **The verdict** compares the two by name, table by table, column by column. Compatible: a
  schema, table or index added; a column added nullable or with a default (a serial's sequence
  is one); a type widened; NOT NULL dropped; a default changed; a foreign key or an index
  dropped; a unique index on new columns only. Not: a schema, table or column dropped (a rename
  is a drop and an add); a column added NOT NULL without a default; NOT NULL set; a type narrowed
  or changed; a primary key changed; a foreign key given to a column there before; a unique
  index on columns there before, or an index made unique. Widening: a longer length or none, a
  wider integer or float, a char to a varchar or text, numeric(p,s) when neither its integer
  digits nor its scale shrink.
- **For YT Cluster** (a library): `sge::dbm_rollout::diff(before, after)` - two snapshot texts,
  as `snapshot_text` gives them - is the `Rollout`; `Rollout::parse` reads a diff file back
  (a CI's, or a kept one), refusing one whose verdict is not its lines'; `Rollout::to_yaml`
  writes one; `Mark::of` reads a snapshot's mark.
- **Not judged** - a snapshot does not hold them: CHECK constraints, functions, triggers, a
  view's query (a view is read as a table: its columns), an index's expression and WHERE, a
  second index of a column that has a stricter one.
- Tests: `dbm_rollout_test.rs` - the types that widen, the mark, each rule, the file written
  and read back, the patch applied; on a database of the test's own, three migrations
  snapshotted, their marks, indexes and verdicts; `sge diff` on two files.

## Built in YT Cluster (2026-12-02)

Decided with the owner on the day: a CI's diff file travels among the roll's scripts; `yt:roll
force` is the operator's word to force; the pause is ytserv refusing the write.

- **The diff**, first found: `rollout-<version>.yaml` among the roll's scripts (the archive, the
  folder, the commit; sge never takes it for a script - its scripts start with S, P, V or R); the
  one kept from that roll's last verdict; else the trial - a follower that has not run the
  version, the origin when it is one, paused by the leader's grant (refused below YT's
  `min_cluster_size` participants),
  its snapshots before and after the migration diffed with `dbm_rollout::diff`. A follower that
  cannot pause for itself gives way to the next; the quorum ends the search.
- **The verdict** before any other node runs: compatible - in turn as before; not - the
  operator's row refused (what is not, and the staging advice); `yt:roll force` - all at once,
  writes to the changed tables refused meanwhile. No diff and no follower to try it on: as not
  compatible, forced pausing the whole database.
- **The gate:** the cluster setting `sge_rollout`, held by every node before the first runs:
  the columns the roll adds and the tables it pauses. A write setting an added column to
  anything but its constant default (NULL when it has none) is refused where it is written; a
  member without the column leaves it out of a row holding that default - the value it will
  hold once migrated. NULL beside a DEFAULT is refused: there it would become the DEFAULT. Closed when the roll is on
  every node; a halt lets the paused writes go; a refused roll's trial node stays paused until
  forced on, or resumed by its operator.
- **Where it does not judge:** a version some node has run already gets no gate - a leader catching up a node
  that joined later, or a roll begun before the gate. A default that is an expression (`now()`,
  a sequence) is never taken for the value a row holds: such a column is set once the roll ends.
- Code: YT Cluster `ytserv/src/state/rollout.rs`, `sge_rollout.rs`; operators' notes:
  `sge_worker.md` §5 "The gate"; tests: `rollout_test.rs`, yt-cluster-lite/tests
  `topology/38b_rollout.sh` (a compatible roll tried on a follower under writes, one refused by
  its diff file and forced, one with no follower to try it on).
