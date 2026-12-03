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
- **Limits:** 32 proposals per member, group names up to 80 bytes, titles up to
  120 bytes, descriptions up to 2000 bytes, member names up to 40 bytes.
- **You trust the web app's publisher.** Your keys live in the identity delegate
  on your own node, and only this web app can ask it to sign. But whoever holds
  the web app's publishing key can publish a new version of the page, and that
  page could ask the delegate to sign any of your own records, or to export your
  keys (the export exists so keys survive a future delegate upgrade). The same
  is true of any app that keeps keys for a web page.
- **A stolen key can freeze your vote.** Your newest vote wins by a counter you
  sign. Someone holding your key can sign a vote with the largest possible
  counter, which nothing can then replace.
- **State grows with the group.** Each member can add 32 proposals and vote on
  every proposal, so the number of records grows with the square of the group
  size. It is designed and tested for groups of about 5 to 20.

## Try it

You need Rust (the pinned toolchain installs itself from `rust-toolchain.toml`),
the `freenet` and `fdev` binaries, `dx` 0.7 (`cargo install dioxus-cli --version 0.7.10`),
and Python 3 with `cryptography` (used to make the local network's keys).

Everything below runs on a private network of Freenet nodes on your own machine
(one gateway and four peers on 127.0.0.1). It never touches the public network.

**The scripted demo** (the scenario from the specification, each person on their
own node):

```sh
scripts/demo.sh            # add --step to pause before each step, e.g. while recording
```

It creates a group, admits Alice, Bob and Dave, has Alice delegate to Bob and Bob
to Carol, Carol vote Yes and Dave vote No, and checks the result is 3 Yes / 1 No,
read through a different node. Then Alice votes No herself and it checks 2 Yes /
2 No. The network is left running so you can open it in a browser.

**The web app.** It needs a running local network: the one the demo left
running, or a fresh one from `scripts/devnet.sh start`.

```sh
scripts/publish-ui-local.sh 1     # publish to node 1; prints the URL on every node
```

Open the printed URL for node 1 (Alice), 2 (Bob), 3 (Carol) and 4 (Dave) in
separate browser windows, or private windows, since each node holds its own
keys. Use it by hand:

1. On one node, **Start a group** with your name. Copy the group link.
2. On another node, paste the link into **Join a group** with a name. You get a
   join code; send it to the creator.
3. The creator pastes it into **Add a member**. The newcomer's page switches to
   the group by itself.
4. Propose something, pick a representative, vote, and watch the picture and
   the totals update on every page.

Stop the network with `scripts/devnet.sh stop` (with the same `LD_DEVNET_DIR`
the demo printed).

**The command-line client:** `cargo run -p ldctl -- --help`. Each command takes
`--node ws://127.0.0.1:<port>/...` and `--key <file>`; `scripts/demo.sh` shows
every command in use.

## Tests

`cargo test` covers the shared logic natively. The other two run the compiled
contract: in Freenet's merge checker, and on real Freenet nodes.

```sh
cargo test --workspace          # resolution, authorization, replay, merge laws, delegate, CLI, UI layout
scripts/verify-merge.sh         # Freenet's own merge checker (fdev verify-merge) on generated states
scripts/sync-test.sh            # concurrent writes on four nodes; all five must converge to identical bytes
scripts/e2e-ui.sh               # the web UI in real browsers (Playwright) on a fresh devnet; --demo opens the demo group read-only
```

The merge-law tests build random valid states, including the 32-proposal limit
and votes dropped with their proposal, and check on exact bytes that merging is
idempotent, commutative and associative, and that applying deltas gives the same
result as merging whole states.

## Deploying to the real network

The app is published at web-container contract
`J52J2Q7grC4RM7FfrLkekGpxoE2aDY9PjHBd4XD6ysQS`. With a Freenet node running,
open:

    http://127.0.0.1:7509/v1/contract/web/J52J2Q7grC4RM7FfrLkekGpxoE2aDY9PjHBd4XD6ysQS/

That address is fixed by the publisher's signing key together with the pinned
web-container contract (`published/website-container.wasm` and
`published/website.parameters`). Releases are published from `main` with:

```sh
LD_UI_SIGNING_KEY=/path/to/key.toml scripts/publish-ui.sh --check   # guards and build only
LD_UI_SIGNING_KEY=/path/to/key.toml scripts/publish-ui.sh update    # publish a new version
```

The script refuses to run unless the tree is clean and equal to `origin/main`,
the key file is outside any git tree with mode 600 and matches the recorded
parameters, and the build output contains no key material.

The group contract and identity delegate are built only with
`scripts/build-wasm.sh`. Their addresses are hashes of their bytes, so changing
them (including a compiler or dependency bump) gives every group a new address.
Groups made with an earlier build stay at the old one; this proof of concept has
no migration between contract versions.

## How it was built

`docs/implementation-log.md` records the decisions, reviews and fixes in order.
