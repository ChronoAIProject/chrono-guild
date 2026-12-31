# 5. Require proof of a person for some operations

**Decision.** Everything that decides who has access, where events go or how far agents may go needs proof of a person's choice. Guild checks with NyxID at that moment. An assertion from a proxy alone cannot supply it.

Normally the person signs in with a client that only people use, such as the web board. Two narrower proofs are available. A person can [confirm one answer](../../spec/security.md#an-answer-confirmed-elsewhere) in a private chat. On a page they can [approve one exact request](../../spec/security.md#one-request-approved-on-a-page) to set up a runtime, connection, department, coordinator, schedule or an agent of their own. Each proof has its own list of clients, empty by default. The person's current rights still apply. A request approved on a page cannot raise a limit or relax a review.

**Why.** A limit holds only if an agent cannot lift it. An assertion says who the subject is. The proof of one choice also says what the person approved. Guild can verify the exact call and its bytes. A product can receive a signing secret directly without putting the secret on the page.

**Cost.** The issuer has to show and record the whole choice. The product must keep the approved bytes, send them unchanged and ask again if anything changes. If NyxID does not answer, Guild cannot use the approval.

**What would change it.** Before adding another operation, decide what the person must see and which checks still need a signed-in person. An operation whose effect can change between approval and use needs a revision or another way to bind that choice.
