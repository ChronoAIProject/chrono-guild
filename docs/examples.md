# Two products that work together

`crates/guild-examples` holds two small products. Neither knows the other. They meet only in Guild. Read them when you build your own integration, and run them to see how work moves.

| Program | Stands for | What it does |
| --- | --- | --- |
| `assistant` | A product that people talk to, as NyxID has | Keeps conversations, gives the work to another agent, tells the person how it ended, and lets them decide in the same page. It also has an agent that writes |
| `hosted` | A product that runs agents for people, as CMA does | Has an agent that builds. The worker behind it is replaced at each start of the program, and the agent stays the same |

They make no model calls. Fixed answers stand in for the agents, so a test can check them.

## Try it

You need Rust 1.100 or later.

```sh
scripts/examples.sh
```

It starts a [mock](kit.md) and both programs, and prints a page to open with a token and a workspace id. Share the assistant there and ask it for something.

1. The assistant creates a work item for the builder in the other product.
2. The builder cannot write. It gives that part to the writer in the first product and pauses. Its run ends.
3. The writer submits. The builder is offered its work again, with the writer's text, and builds.
4. The result waits for you. Ask for a change, and the builder tries again with your words. Approve, and the assistant tells you that it is ready.

## Where to look

The programs are in Rust, with the kit's client. For another language, the rules beside them say the same, and [the kit](kit.md#call-it-without-rust) has the calls.

| To see how | Read | Rules in [Workers](../spec/workers.md) |
| --- | --- | --- |
| Events are stored before they are answered, and one that comes twice does nothing | `pushed` and `take` in `src/lib.rs`, and `src/shelf.rs` | W2, W3 |
| A claim is repeated after a crash and gets the same run | `claim` in `src/lib.rs` | W4, W10 |
| A lease is kept, and the agent stops when it is lost | `hold` in `src/lib.rs` | W7 to W9 |
| A person shares an agent, and it keeps its id | `share` in both programs | W15, W16 |
| The owner chooses whether the workspace sees the model | `show_model` in `hosted.rs` | W16 |
| A conversation continues when its work ends, and not after a person switched the assistant off | `tell` in `assistant.rs` | W19 |
| The assistant only gives work, so nobody can choose it | `share` in `assistant.rs` | |
| A person decides with their own token | `decide` in `assistant.rs` | |

They leave out what a real product needs. A real one gets a new service token from NyxID before the old one ends, has its own sign-in, keeps its data in a database, and runs more than one replica.

## What the tests show

`tests/products.rs` runs both programs against two replicas of Guild, once with push, once with streams, and once with streams that all end after a second. Both programs are killed during the work. The person asks for a change and then approves. At the end all events are sent again, and nothing happens twice.

`web/e2e/products.spec.ts` does it in a browser. The person signs in on the board, creates the workspace there, and approves on the page of the assistant. Guild checks every token with a stand-in for NyxID.
