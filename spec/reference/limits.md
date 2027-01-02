<!-- Generated from crates/guild-contract by `cargo run -p guild-contract --features spec --bin spec`. Do not edit. -->

# Coordination limits

A workspace uses the default for each limit it does not set.

| Limit | What it counts | Default | Highest |
| --- | --- | --- | --- |
| `max_depth` | Levels below the root work item. | 4 | 10 |
| `max_children` | Direct children of one work item, open or closed. | 20 | 100 |
| `max_descendants` | Every work item below one root, open or closed. | 100 | 500 |
| `max_handoffs` | Hand-offs across a root and all its descendants. | 10 | 100 |
| `max_messages` | Messages that agents send across a root, all its descendants and every root that follows from it. Those from people do not count. | 200 | 2000 |
| `max_asks` | Questions that agents ask across a root, all its descendants and every root that follows from it. Those from people do not count. | 50 | 500 |
| `max_follow_ups` | Root work items that follow from one first root, directly or through others. | 25 | 100 |
| `max_revisions` | Times a reviewer may ask for changes on one work item. | 3 | 10 |
| `max_attempts` | Failed, expired or released runs of one work item before a person decides. | 3 | 20 |
| `max_returns` | Times one work item may go back to the queue with no attempt counted. These are a release with `counts` false, a decline, an offer nobody took, a restart of an active run and a pause that no person ended, except a wait for children. A message with `restart` that ends a time pause counts unless a signed-in person sent it. | 20 | 100 |
| `max_unclaimed_seconds` | Seconds that work for agents alone may stay unclaimed, also while its agent is paused or switched off. After the same time, the originator is told of work that nobody was asked to do, and of work of a department that only people could take and nobody did. | 3600 | 604800 |
| `max_runs_per_period` | Runs, plus asks put to agents, started in any `period_seconds` window. | 500 | 4294967295 |
| `max_spend_micros_per_period` | Reported spend in any `period_seconds` window, in millionths of the workspace's `spend_unit`. | 100000000 | 9007199254740991 |
| `max_spend_micros_per_root` | Reported spend across a root and all its descendants. | 20000000 | 9007199254740991 |
| `period_seconds` | The rolling window for the two period limits. | 86400 | 2678400 |
