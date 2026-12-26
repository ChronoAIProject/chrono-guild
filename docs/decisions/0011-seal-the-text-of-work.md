# 11. Seal the text of work

**State.** Accepted and built, with a few differences that [As built](#as-built) lists. Everything stored before must be sealed before the first production use.

**Decision.** Guild seals the whole JSON body of every document that can hold text from people or agents. It uses the data keys that [already seal secrets](../operations.md#encryption-at-rest). The search fields stay readable. Titles are not among them, and `q` still finds their words.

## What it protects

The database's own disk encryption protects a stolen disk. It does not protect a backup that was read out, a leaked connection string or a look by someone who runs the database. In all of these, the reader would see goals, inputs, results, messages and comments in plain text. With this decision they see ids, states, times and who works with whom.

It does not help against someone who controls a running replica, or who may use the outside key. It is also no protection between workspaces. The checks in the service do that.

## The choices

| | A. As today | B. Seal single fields | C. Seal whole bodies |
| --- | --- | --- | --- |
| What a reader of the database learns | Everything | Titles, labels and structure | Ids, states, times and relations |
| Where the code is | Nowhere | In every type, and in each new one | In one place in the store |
| What a forgotten field does | | It stays readable | Cannot happen |
| Title search | Words in the title | The same | Keyed hashes of the words |

We chose C. [Record 9](0009-stored-documents.md) already keeps the body apart from the search fields, so the store can seal it without knowing what is in it.

## What it costs

- **Search.** `q` matches whole words in the title and the exact key. A hash of each word, made with a key and the workspace id, can do the same. It cannot match parts of words, ignore spelling or search in goals and messages. The contract promises none of that. If we want it later, we need a search index that holds plain text, and then this protection ends there. Equal words have equal hashes within a workspace, so a reader can count how often a word appears.
- **Filters.** No change. They use the search fields. Those hold ids and states. The names of labels would have to be hashed too if a filter for them comes.
- **Size.** Sealed bytes do not compress. In a test with 8,000 work items of 733 bytes on average, plain text took 2.8 MB on disk. Sealed bodies took 6.7 MB as bytes and 8.9 MB as Base64. So the bodies take about 2.4 times the space. The text of the test repeats itself, so real text will compress less and the difference will be smaller. A body near the largest size that MongoDB takes must leave room for 28 bytes and the name of the key.
- **Speed.** The stored answers of requests are sealed on every write already, and their latency did not measurably change when that got a data key. OpenSSL seals one KiB with this cipher in 0.2 microseconds on one laptop. A commit takes milliseconds. We expect no visible difference, and the build must measure it. There are no calls to the key service for it.
- **Operations.** Nobody can read a body in a database tool. Support then needs a command that opens one document and writes an audit record.
- **Losing the outside key** then loses the text of all work, and not only the signing secrets. The key must be protected against deletion, and a restore from a backup must be tested together with the key.

## Rules

- The body is bound to its collection and record, as sealed values are today.
- The same background job seals what is stored already. The same two steps apply, so older replicas can read everything while a new version rolls out.
- Every kind of document is sealed unless a list names it. The list starts with the record of outages and the data keys. So a new kind is never forgotten.
- Text goes to Valkey only sealed. Events hold ids, states and at most one short line of progress, and they do not go through Valkey.
- A test looks for a known text in all collections, in Valkey and in the logs after a full run, and fails if it finds it.

## What would change it

A need to search inside goals or messages. Or a rule that each customer brings a key of their own, which would need one data key for each workspace. That is possible later, because each body names its data key. It would also make the text of a deleted workspace unreadable at once.

## As built

- **No hashes of words are stored.** `q` compares titles after Guild has read and opened them, as it did before. So a reader of the database cannot count equal words either. If lists of many work items get slow, the hashes described above can come later.
- **Labels are found by keyed hashes.** The filter `label` came later. Its key is random, is stored once and is sealed like the text. The hash includes the workspace. So a reader of the database can count equal labels within one workspace, as the consequences below accept for words.
- **Names of departments and projects are no search fields any more.** Guild reads those of the workspace to find a name that is taken.
- **The background job looks at every document once,** and again only after the outside key changed. So no search field is needed for it.
- **A new database seals from the start.** An existing one needs a setting, because an older replica cannot open a sealed document.

## What follows for titles and the outside key

- Titles may become searchable through keyed hashes of their words. A reader of the database could then count equal words within a workspace. We accept that.
- One outside key wraps the data keys. Losing it means losing the text of all work, so an operator must protect it against deletion and test a restore together with it. A second key in another place can wrap the same data keys later without sealing anything again.
