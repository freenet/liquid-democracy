# Implementation log

How this proof of concept was built, in order, with the decisions and the reasons
for them. It was written by an AI coding agent (Claude) working from Ian Clarke's
specification, with other agents doing parts of the work and reviewing it.
Times are US Central, starting 2026-12-02.

## 22:17 Reading before writing

The first step was reading, not coding: Freenet's dApp-building guide (how
contracts, delegates and web apps fit together, and the rules a contract's merge
must obey), and the Freenet design language and mood board for the look.

Three facts from that reading shaped everything after:

- **A contract's merge must be order-independent.** Every peer holding a group
  merges updates in whatever order they arrive, and the network checks that the
  merge is idempotent, commutative and associative over every state a contract
  accepts, including states an attacker assembles from old signed records.
- **A contract must not read a clock.** Two peers with different clocks would
  reach different results. So "latest vote wins" cannot mean "latest by
  timestamp" in the contract.
- **A web app published on Freenet has no browser storage.** It runs in a
  sandboxed frame, so private keys cannot live in the page. They live in a
  *delegate*, a small program on the user's own node that holds secrets and
  signs on request.

## 22:20 The design note

Before any code, a one-page design was written and sent to the coordinating agent
for review. The main decisions:

- **One contract per group.** Its parameters are the creator's public key plus a
  random number, so the group's link stays the same even if the contract code
  changes later.
- **The state holds only signed records, never totals.** Group name and member
  admissions are signed by the creator; proposals, delegations and votes are
  signed by the member they belong to. Results are computed by each reader from
  the records. Nothing a relaying peer could alter is trusted.
- **Each member's newest record wins, by a counter inside their own signature.**
  A vote or delegation carries a sequence number the member signs. The contract
  keeps the highest one; an equal number is broken by the signature bytes, so
  every peer picks the same record whatever order they arrive in. An old vote
  replayed later loses. The client picks the number as the larger of "one more
  than the last I saw" and the current time, so even a client with stale data
  moves forward, but the contract itself never reads a clock.
- **Withdrawing a vote is a new vote saying "none"**, with a higher number, so
  it cannot be undone by replaying the earlier vote.
- **Joining is two steps.** A newcomer's own node generates their key and they
  send the creator only the public half (a "join code"). The creator never holds
  anyone's private key, so the creator cannot vote as anyone else. River's
  one-step invite, where the inviter generates the key, was considered and
  rejected for that reason.
- **Vote resolution is a pure function of the records**, written once in a
  shared Rust crate and used by the contract tests, the command-line tool and the
  web app, so all three count votes with the same code.

## 22:25 The shared crate and the contract

The core was written first, by hand: record formats and the exact bytes each
signature covers (each record type gets its own tag, and every signature includes
the group's parameters, so a signature for one group or record type cannot be
reused for another); the merge ("take every record either side has, then keep one
per key by a fixed rule"); a check that a state is exactly what the merge would
produce; and a compact summary so two peers can tell what the other is missing
(16 bytes per record) and send only that.

One limit needed care: each member may have at most 32 proposals. The rule keeps
each member's 32 earliest, ranked only against that member's own proposals, so
nobody can push out anyone else's. Votes on a proposal that is dropped are
dropped with it. This is the kind of rule that commonly breaks order-independence,
so it was singled out for review and testing.

## 22:30 Work split across agents

With the core in place, three pieces were handed to separate agents, running in
parallel:

- **A test suite** for every case in the specification (ordinary voting, one-step
  and many-step delegation, overriding by voting directly, withdrawing, revoking
  and reassigning, uncast votes, cycles, a cycle broken by a direct vote,
  tampering with every signed field, replay, convergence) plus a fuzzer that
  builds thousands of random valid states and checks the merge laws on exact
  bytes.
- **The identity delegate**, which holds each user's key per group and signs.
  It answers only this web app, and only signs this app's record formats.
- **The command-line tool `ldctl`**, plus a script that runs the video scenario
  and another that tests synchronization between separate nodes.

A small local Freenet network script was also written: one gateway and four
peers on this machine, isolated from the public network (no auto-update, no
telemetry, connected only to each other).

## 23:00 Early review

Because the contract and its signatures are the security-critical part, they were
reviewed before the user interface was built, by reviewers that had not written
the code: one focused on authorization and the delegate's signing rules, one on
the merge laws, and an independent model (OpenAI's Codex) as a second opinion.

Findings and what changed:

- **Codex** found that a vote sent as an update carried the voter's admission
  record and the proposal, but not the proposal *author's* admission. A peer that
  had not yet heard of that author would have dropped the vote. Fixed: the update
  now carries every record the vote depends on.
- **The authorization review** found no way to forge or replay a vote, but
  showed the delegate would sign any record of this app for the group, including
  one naming someone else as the voter. Fixed: the delegate now signs only
  records that name its own key, and only signs member admissions for the
  group's creator.
- It also found that a join code could carry an existing member's key under a
  new name, which could rename that member. Fixed: admitting a key that is
  already a member is refused, and join codes now carry a checksum so a typo is
  rejected instead of admitting a key nobody holds.
- Names and titles now reject blank text and invisible control characters
  (including ones that can make one name look like another).
- It also asked how the creator's key could exist before the group, since the
  group's parameters contain that key. The delegate gained a "start a group"
  request that makes the key and the parameters together.

## 23:15 It works end to end

On the local network, with each person on their own node:

> Alice delegates to Bob. Bob delegates to Carol. Carol votes Yes. Dave votes No.
> Result: 3 Yes, 1 No. Alice votes No herself. Result: 2 Yes, 2 No.

The script checks those numbers by reading the group from a node other than the
one that made the change. A second script has members act at the same time on
four different nodes (proposals, a delegation cycle, a vote changed twice in
quick succession, a withdrawal); all five nodes ended with byte-identical state.

The test suite (48 integration tests at that point) passed, the fuzzer exercised the 32-proposal limit
67 times in 200 random cases, and Freenet's own merge checker (`fdev
verify-merge`) ran 32 cases on generated states: all held, none inconclusive.

## 23:45 The merge-law review

The third reviewer's job was to break order-independence. It wrote its own fuzzer
with the proposal limit lowered from 32 to 3, so the limit was hit in almost every
case, and fed it states an attacker could assemble from real signed records,
including second valid signatures on the same message. Every law held on exact
bytes across 4,000 cases.

The reviewer also checked that its fuzzer could fail: it moved votes ahead of
proposals in the update code, and the fuzzer caught that on every seed. Its first
version had not caught it, because it built its test states with the same update
code it was testing, so a broken update also produced broken test states. It
fixed the generator before trusting the result.

One finding was fixed: a peer re-checked the signature of every record in an
incoming update, even records it already held, so an update stuffed with copies
cost one signature check per copy. Records already held or repeated are now
passed over before any signature check.

The rest are known limits, written up in the README rather than changed: a member
whose key is stolen can have their vote frozen by the thief; if a rename feature
were ever added it would need the same "newest wins" counter as votes; and each
member can add up to 32 proposals, so state grows with the number of members.

## 00:30 The web interface and the picture

The interface was specified on one page before an agent built it: one screen,
no settings, wording for someone who has never heard of liquid democracy, and a
picture as the centrepiece. The picture puts members around a circle (Freenet's
ring motif) in a fixed order, so nobody jumps around when votes change. An arrow
means "lets this person vote for them". On a proposal, direct voters are filled
in and labelled Yes or No (never colour alone), a circle grows with the number of
votes that end there and says "x3", an arrow carrying a vote is drawn in that
vote's colour, and the arrow of someone who voted themselves turns dashed and
faded. Members whose chain ends nowhere, or loops, are hollow and say "not
counted".

The page never counts votes itself: it calls the same counting code as the
contract tests and the command line tool. It never holds a key either: every
action is signed by the identity delegate on the user's own node.

It was tested the way a viewer would use it: four separate browsers, each
talking to its own node on the local network. Carol started a group, the others
joined by link, Carol pasted in their join codes, and each page switched to the
group by itself. After the delegations and votes every page showed 3 Yes, 1 No;
after Alice voted No every page showed 2 Yes, 2 No. No browser logged an error.

## 01:15 The final review

With everything working, the whole app was reviewed again by four reviewers
that had not written it, each with a different brief: one hunting for bugs,
one checking every line of the specification and whether each test could
actually fail, one using the app as a first-time visitor would, and Codex.

None found a flaw in the counting or in the contract. What they found was in
the parts a person touches:

- **Codex:** the page showed a vote as cast the moment it was signed, before the
  node had accepted it, so a rejected vote stayed on screen. Now a change
  appears only once the node confirms it.
- **The bug hunt:** a vote could be lost if you clicked away while it was being
  signed, because the work was tied to the part of the page you left; a reply
  from the identity delegate that arrived late could be handed to the next
  request; and an update the page could not apply was dropped instead of
  triggering a fresh copy of the group. On the command line, a vote that lost to
  a newer one cast on another machine was still reported as cast, and a member
  could name a proposal after the first letters of another proposal's id to
  capture votes meant for it. A join code pasted into the wrong group would
  admit a member nobody could sign for there; join codes from the web app now
  name their group.
- **The newcomer:** the picture showed "x3" but nothing said in words where the
  votes ended up; an overridden delegation was only explained on hover, which a
  video viewer cannot do; labels were too small on a phone; "not counted" was
  used both for "hasn't voted yet" and "caught in a loop"; picking a
  representative who already delegates to you made a loop without warning; and
  a browser opening the demo group could not see it at all, because watching
  required joining.
- **The specification check:** every requirement was delivered and every
  required test could fail if the behaviour broke, but the browser test was
  never saved in the repository, and the picture would overlap at 20 members
  if two neighbours both carried many votes.

Two suggestions were declined, with reasons. Removing the delegate's key export:
Freenet's guidance is that a delegate must be able to hand its keys to its own
next version from the first release, or every user's keys are lost at the first
upgrade. Removing the 32-proposal limit: without a limit the group's state, which
every reader downloads, could be grown without bound by one member.

## 05:50 Fixes, and a test that drives real browsers

Every finding was fixed except the two declined above. The largest changes:
signing and sending now carry on even if you leave the screen; the page ignores
a reply meant for an earlier request; an update it cannot apply makes it fetch
the whole group again; and anyone with the link who is not a member sees the
group read-only, so the video can show the command-line demo group in a browser.

The picture was reworked from the newcomer review: someone who voted
themselves reads "No (own vote)" and their unused arrow is visible in both
themes; members who are not counted say whether they have no vote yet or are in
a loop; the legend lists only what is in the picture; and the sentence under
your vote says where it ended up ("Your vote counts 2 times: yours and Bob's").
Choosing a representative who already relies on you asks first, because it
makes a loop.

The browser test is now part of the repository (`scripts/e2e-ui.sh`). It starts
a fresh local network, publishes the app, and drives five browsers: the four
people of the specification's scenario, each on their own node, plus a watcher
who is not a member. It checks 3 Yes / 1 No and then 2 Yes / 2 No on every page,
that the watcher sees the same, that a reloaded page comes back, that a loop and
an unresolved member are counted correctly, and that no browser logged a single
error.

Final check, on the committed code: the test suites, Freenet's merge checker
(32 cases, all held), the demo (3-1, then 2-2) and the five-node
synchronization test all pass.

## 06:30 Published

Ian made the three remaining decisions: a public repository at
`freenet/liquid-democracy`, a footer that links to it, and publication on the
real Freenet network with a new key used only for this app.

Before the first push, the whole history was checked for anything private:
paths on the build machine, email addresses, session links and key material.
The publish script refuses to run unless the code is exactly what `main` holds,
the key file sits outside every repository with private permissions, and the
built page contains no key material. A fresh copy of `main` rebuilt the
contract and delegate byte for byte, so anyone can check that the published app
was built from this source.

The app was published through an ordinary peer started for the purpose, then
checked in two separate browsers attached to two different peers on the live
network: one person started a group, the other found it by link and was
admitted, and both pages showed 2 Yes, then 1 Yes and 1 No after the second
person voted themselves. Neither browser logged an error.

The app's address: web-container contract
`J52J2Q7grC4RM7FfrLkekGpxoE2aDY9PjHBd4XD6ysQS`.
