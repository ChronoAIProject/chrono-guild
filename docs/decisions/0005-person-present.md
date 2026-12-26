# 5. Require proof of a person for some operations

**Decision.** Everything that decides who has access, where events go, or how far agents may go needs a NyxID access token of a client that only people use, such as the web board. That covers workspaces, members, departments, runtimes, connections, triggers, their secrets, raised limits, relaxed reviews and every `decision`. The assertion from the NyxID proxy is not enough. Guild checks the token with NyxID at that moment.

**Why.** A limit is only hard if an agent cannot lift it. An assertion says who the subject is. It does not say that a person is there, so it does not count for these operations. An agent that hits a limit must never be able to answer its own decision. An agent can also lead a department, so the rule covers every path that leads out of a stop, not only the answer.

**Cost.** A page for people needs its own sign-in with NyxID. It cannot only go through the proxy. A person cannot answer a decision through a chat assistant alone. The assistant can link to the board. When NyxID is down, nobody can do these things.

**What would change it.** A way for a person to approve one exact request, which Guild can verify.
