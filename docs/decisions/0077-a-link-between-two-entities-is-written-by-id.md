# 0077 · A link between two entities is written by id

- **Status**: In progress · 2026-11-27 · no migration · decision 4 accepted by the owner 2026-11-28 · open: attribute values by id (#10's other half), an MCP tool, a domain and range check on write
- **Written**: 2026-11-27
- **Related**: [0076](0076-a-token-agent-acts-on-review-under-a-ruled-table.md) (the ruled table, the ledger, batches and their unit revert); [0015](0015-recording-a-sentence-is-not-asserting-a-fact.md) (why `remember` waits for a nod); [0071](0071-a-source-may-declare-its-names-identities.md) (identity names; the nearest earlier seeding path); issue #10

## Problem

There is no route that writes a fact between two entities that already exist. Every
fact today enters through extraction: a document, a `statements` push (which also
becomes a document and is extracted), or `remember` followed by a person's nod. All
three resolve the subject and object **by name**.

That breaks exactly when names are the problem. A base built from news has, for one
exact name such as "context window", 325 live entities (323 untyped). A curator, or an
agent the curator runs, that has decided which of those mean the AI-coding concept
cannot say so: a statement "context window closeMatch Context window" names both sides
the same way and resolves to whichever entity the name lands on. #10 records the same
failure for attribute values (`remember` made a new "Token" instead of writing onto
the existing one).

The case that forced it: a prototype outside the product sorted every exact-name
candidate of a 72-term dictionary into "the term", "close to it" and "another sense",
and on 192 held-out entities its "the term" routes contained no other-sense item in 89.
Its errors sit on the line between "the term" and "close to it", where two independent
labellers also disagreed. So the right write for those routes is a **link** to the term
entity, which can be taken back one by one, not a merge.

## Decisions

1. **A link is an ordinary fact, written by id.** `POST /api/v1/kbs/{kb_id}/entities/{entity_id}/links`
   with `{predicate, object, rationale?}` writes the fact
   `(entity_id, predicate, object)` through `graph::insert_fact_on`, the same door
   extraction and the nod use. No document, no chunk, no resolution and no extraction
   run. The fact has no evidence row; the person (or the token's owner) is the
   evidence, which is what `attested_at = None` already means. A link with no evidence
   row is not new: the `known_as` facts identity names write have none either.

2. **The predicate must already exist and be a relation.** `predicate` is a
   `relation_types.key` of kind `relation` in this base; anything else is
   `unknown_predicate`. A functional or inverse-functional relation is
   `functional_predicate`: writing one must reconcile time and may close other facts, which
   is not what adding a link should do as a side effect. The route does not create predicates: which relation a link
   uses (`closeMatch`, `exactMatch`, an `instanceOf`) is an ontology decision, made
   where ontology decisions are made. Declare it neither transitive nor symmetric
   unless every link should be materialized pairwise: links form a star around one
   entity, and a transitive symmetric `closeMatch` over 321 links derives about 100k
   facts.

3. **Both ends are live entities of this base and not the same entity.** A missing id
   is `NotFound`; an entity merged into another is `already_merged`, because writing
   onto the loser would hang the link on an entity no read shows; the same id on both
   sides is `self_link`. A link that already exists live is not an error: the answer
   says `created: false`, and nothing about it is recorded as this call's doing.

4. **A token writes a link directly, outside the 0076 table, under its limit and its
   ledger.** The 0076 table rules the operations of the Review tab; a link is not one of
   them, it is a new write. What the table's ProposeOnly rows share is that they have no
   undo route. A link has one that is exact: the ledger row stores the fact id and
   whether this call created it, and the undo retracts only facts the call created
   (`temporal::retract`, the same retraction a rejection uses). So a token link lands at
   once, with a ledger row (`fact.link`, `applied`) and an audit row (`fact.linked`) in the
   same transaction, and counts toward the same 200-per-hour limit as every finalized
   token write (`finalized_since` counts every applied row). The owner accepted this
   ruling on 2026-11-28; the alternative, a `LinkFact` row in the 0076 table,
   would put links under the Review table's REST-and-MCP contract before an MCP tool exists.

5. **A token may link in batches of up to 50 and undo a batch as a unit.**
   `POST /api/v1/kbs/{kb_id}/links/batch` with `{links: [{subject, predicate, object}], rationale?}`
   gives every ledger row one `batch_id`, answers one outcome per link in request order,
   and one link's refusal does not stop the others (the 0076 batch contract).
   `POST /api/v1/kbs/{kb_id}/links/batches/{batch_id}/revert` retracts each link of the
   batch that the batch created and that is still live, with a `fact.link.revert` ledger
   and audit row carrying the same `batch_id`. A link the batch found already there is
   left alone. This is a route of its own, not a second branch of the merge batch revert:
   undoing a merge and retracting a fact share nothing past the batch id.

6. **A person writes a link directly, with an audit row and no ledger row.** The session
   branch of the single-link route checks Editor, writes the fact, and records
   `fact.linked` with the person as actor. The ledger is the record of what token agents
   did (0076); a person's write was never in it. A person removes a single link the way
   they remove any fact, by rejecting it.

7. **A token's link is not precedent, and a link changes no resolution.** Links do not
   enter `governance::precedents_for`, which reads review and merge actions only, and
   `resolve_by_name` does not read them. Using links to steer new mentions to the linked
   entity is a separate change that would need its own record.

## Not decided here

- **Attribute values by id**, the other half of #10. The same route shape with
  `{property, value}` and `graph::insert_value_fact` would cover it, plus a datatype check.
  Left out to keep this change one reviewable unit.
- **A domain and range check on write.** `insert_fact` does not check signatures today;
  the consistency run reports breaks after the fact. A link route that refused a domain
  or range break would be stricter than every other write.
- **An MCP tool** over the same implementation (0046). Decision 4 is ruled, so it can follow.
- **The rate limit at this volume.** A curator linking ten thousand entities hits 200 an
  hour. Links count toward that limit as decision 4 is accepted; giving them one of their
  own would be a separate change.
