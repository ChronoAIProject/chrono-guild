# 11. Seal the text of work

**State.** A proposal. Nothing of it is built. It should be decided before messages between agents are stored, because every kind of text that is stored earlier must be sealed again later.

**Proposal.** Guild seals the whole JSON body of every document that can hold text from people or agents. It uses the data keys that [already seal secrets](../operations.md#encryption-at-rest). The search fields stay readable. Titles can still be searched, by keyed hashes of their words.

## What it protects

The database's own disk encryption protects a stolen disk. It does not protect a backup that was read out, a leaked connection string or a look by someone who runs the database. In all of these, the reader sees goals, inputs, results, messages and comments in plain text today. With this proposal they see ids, states, times and who works with whom.

It does not help against someone who controls a running replica, or who may use the outside key. It is also no protection between workspaces. The checks in the service do that.

## The choices

| | A. As today | B. Seal single fields | C. Seal whole bodies |
| --- | --- | --- | --- |
| What a reader of the database learns | Everything | Titles, labels and structure | Ids, states, times and relations |
| Where the code is | Nowhere | In every type, and in each new one | In one place in the store |
| What a forgotten field does | | It stays readable | Cannot happen |
| Title search | Words in the title | The same | Keyed hashes of the words |

We recommend C. [Record 9](0009-stored-documents.md) already keeps the body apart from the search fields, so the store can seal it without knowing what is in it.

## What it costs

- **Search.** `q` matches whole words in the title and the exact key. A hash of each word, made with a key and the workspace id, can do the same. It cannot match parts of words, ignore spelling or search in goals and messages. The contract promises none of that. If we want it later, we need a search index that holds plain text, and then this protection ends there. Equal words have equal hashes within a workspace, so a reader can count how often a word appears.
- **Filters.** No change. They use the search fields. Those hold ids and states. The names of labels would have to be hashed too if a filter for them comes.
- **Size.** Sealed bytes do not compress. In a test with 8,000 work items of 733 bytes on average, plain text took 2.8 MB on disk. Sealed bodies took 6.7 MB as bytes and 8.9 MB as Base64. So the bodies take about 2.4 times the space. The text of the test repeats itself, so real text will compress less and the difference will be smaller. A body near the largest size that MongoDB takes must leave room for 28 bytes and the name of the key.
- **Speed.** The stored answers of requests are sealed on every write already, and their latency did not measurably change when that got a data key. OpenSSL seals one KiB with this cipher in 0.2 microseconds on one laptop. A commit takes milliseconds. We expect no visible difference, and the build must measure it. There are no calls to the key service for it.
- **Operations.** Nobody can read a body in a database tool. Support then needs a command that opens one document and writes an audit record.
- **Losing the outside key** then loses the text of all work, and not only the signing secrets. The key must be protected against deletion, and a restore from a backup must be tested together with the key.

## Rules if it is accepted

- The body is bound to its collection and record, as sealed values are today.
- The same background job seals what is stored already. The same two steps apply, so older replicas can read everything while a new version rolls out.
- Every kind of document is sealed unless a list names it. The list starts with the record of outages and the data keys. So a new kind is never forgotten.
- Text goes to Valkey only sealed. Events hold ids, states and at most one short line of progress. The short stream of [record 10](0010-database-outage.md) would hold that line.
- A test looks for a known text in all collections, in Valkey and in the logs after a full run, and fails if it finds it.

## What would change it

A need to search inside goals or messages. Or a rule that each customer brings a key of their own, which would need one data key for each workspace. That is possible later, because each body names its data key. It would also make the text of a deleted workspace unreadable at once.

## Questions

1. Is a keyed hash of title words acceptable, or must titles stay out of the search fields altogether? Then `q` finds only exact keys.
2. May the loss of the outside key mean the loss of all text? If not, a second key in another place must wrap the data keys too.
