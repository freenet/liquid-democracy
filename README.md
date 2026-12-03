# Liquid democracy on Freenet

A proof of concept of liquid democracy as a decentralized app on
[Freenet](https://freenet.org). It is small on purpose: enough to make the idea
understandable and to try it with a real group, not a governance platform.

## What liquid democracy is

Every participant has one vote. On any proposal they can vote themselves, or let
someone they trust vote for them. That trust is transitive: if Alice delegates to
Bob and Bob delegates to Carol, Carol's vote counts three times. But Alice can
always vote directly on a particular proposal, and her direct vote replaces her
delegation for that proposal only. She can change or withdraw her delegation at
any time.

## How a vote is counted

For each proposal, each member's vote is resolved on its own:

1. If they voted directly, that is their vote.
2. Otherwise follow whoever they delegate to, and keep following until reaching
   someone who voted directly. A direct vote ends the chain even if that person
   also delegates.
3. If the chain ends with nobody voting, or goes round in a circle, the member's
   vote is not counted.

Each member counts exactly once, so Yes + No + Not counted always equals the
number of members. A direct voter's *weight* is how many members' votes end with
them. Results are recomputed from the signed records every time; no totals are
stored anywhere.

## Architecture

| Part | Where | What it does |
|---|---|---|
| Group contract | `contracts/group` | One Freenet contract per group. Holds signed records: the group's name, member admissions, proposals, delegations and votes. Defines how two copies merge. |
| Shared logic | `common` | Record formats, signature checks, the merge, summary/delta sync, and vote resolution. The contract, UI and CLI all use this same code. |
| Identity delegate | `delegates/identity` | Runs on your own Freenet node. Holds your private key for each group and signs your actions. Only this app's web page can ask it to sign, and only records for that group. |
| Web app | `ui` | The interface, served by your node from a Freenet web container. |
| CLI | `cli` (`ldctl`) | The same operations from a terminal; used for the scripted demo and tests. |

### How decentralization is achieved

- **No server.** A group is a Freenet contract. Every peer that holds it keeps a
  copy and peers exchange the records they are missing. Your own node computes
  the results from those records.
- **Nobody can forge your vote.** Every vote and delegation is signed by the
  member's own key, which never leaves their node. The contract code, which every
  peer runs, rejects anything not signed by the member it names.
- **Copies agree without coordination.** Merging is order-independent: each
  member's latest vote or delegation wins by a counter inside their own signature,
  so peers that see updates in different orders end up with identical state. An
  old signed vote replayed later loses to the newer one.
- **No privileged gateway.** A gateway or peer relays and stores records, but it
  cannot create or change any, and it does not compute anyone's result.

### Trust assumptions and limits

This is for informal experimentation, not for elections with real stakes.

- **The group creator controls membership.** They decide who is admitted and can
  admit as many identities as they like. The system gives one vote per admitted
  identity, not one vote per person, and does nothing about Sybil attacks.
- **The creator cannot vote for anyone else.** Joining is two steps (the
  newcomer's own node makes their key and sends the creator only the public half)
  precisely so the creator never holds a member's private key. A one-step invite
  link, where the creator generates the key, would be smoother but would let the
  creator sign votes as any member.
- **Votes are public.** Anyone with the group link can read every vote and
  delegation. There is no secret ballot and no coercion resistance.
- **No removal.** Members cannot be removed, and there are no deadlines or final
  results: a proposal is a continuously updated poll.
- **Limits:** 32 proposals per member, titles up to 120 bytes, descriptions up to
  2000 bytes, names up to 40 bytes.
