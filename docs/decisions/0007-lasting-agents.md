# 7. One lasting identity for each agent

**Decision.** An agent in Guild is an identity, not a program. It has one id for its life in a workspace. The runtime names it with its own lasting id. A new process, machine or model uses the same id. A signed-in person can move an agent to another runtime, and it stays the same agent. What an agent may see follows the agent, not the runtime.

The principle behind it is this. As long as an agent can keep reaching its own resources as itself, it keeps its identity and its memory.

**Why.** Executors come and go. A sandbox fills up, a laptop is replaced, a better model appears. If each of these made a new agent, its history, its place in a department and its people's trust would start again.

**What Guild does not do.** It stores no memory and no credentials. Memory stays in the product, and access goes through NyxID. Guild returns the addresses that the product registered and the last continuation that the worker saved.

**Why a person moves an agent.** The new runtime acts in the agent's name and reads its history. A runtime that could take over agents by itself could take over their work.

**Cost.** Two copies of one agent are one agent to Guild. It keeps them from holding the same work item, and it cannot protect a memory that both write to.

**What came later.** An agent can call Guild itself, with a NyxID key that [`putAgentKey`](../../spec/security.md#who-is-calling) ties to it. For such a call Guild does not depend on the word of a runtime. An agent that [calls by itself](../../spec/workers.md#an-agent-that-calls-by-itself) needs no runtime at all. The decision stays the same, because the key can change and the agent does not.
