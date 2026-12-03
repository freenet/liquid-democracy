// Browser end-to-end test of the web UI, driven by Playwright. Run it through
// scripts/e2e-ui.sh, which starts an isolated devnet and publishes the UI first.
//
// Environment (set by e2e-ui.sh):
//   UI_ID               contract id of the published UI (required)
//   LD_DEVNET_WS_BASE   node N serves the UI on this port + N (default 7701)
//   LD_E2E_MODE         "main" (default) or "demo"
//   LD_E2E_LINK         demo mode: the group link printed by scripts/demo.sh
//   SHOTS               directory for screenshots (none are taken if unset)
//   PLAYWRIGHT_DIR      a directory whose node_modules has `playwright` and a
//                       downloaded chromium (default: the playwright-skill,
//                       ~/.claude/skills/playwright-skill; `npx playwright install
//                       chromium` there if the browser is missing)
//
// (The identity delegate lives in the node, so every browser on one node shares that node's identities.)
//
// main mode: four members on nodes 1-4 (Carol starts a group, Alice, Bob and Dave
// join by link, Carol admits them by pasting their codes; a repeated code and a code
// made for another group are refused), proposal, delegations, votes (Yes 3 / No 1 on
// all four pages, then Yes 2 / No 2), a reload, a non-member (on the gateway, node 0) opening
// the link and watching, that person joining from the watch view, and a group with a loop and
// an unresolved member. Every browser context must end with zero console errors and
// zero page errors; none are filtered.
//
// demo mode: a browser with no identity opens the group scripts/demo.sh made and must
// see it read-only with Yes 2 / No 2.
import { createRequire } from 'node:module';
import fs from 'node:fs';
import path from 'node:path';

const HOME = process.env.HOME;
function loadPlaywright() {
  const dirs = [process.env.PLAYWRIGHT_DIR, `${HOME}/.claude/skills/playwright-skill`, `${HOME}/.claude-main/skills/playwright-skill`].filter(Boolean);
  for (const d of dirs) {
    try {
      return createRequire(path.join(d, 'package.json'))('playwright');
    } catch (_) { /* try the next */ }
  }
  return createRequire(import.meta.url)('playwright');
}
const { chromium } = loadPlaywright();

const ID = process.env.UI_ID;
const WS_BASE = Number(process.env.LD_DEVNET_WS_BASE || 7701);
const MODE = process.env.LD_E2E_MODE || 'main';
const SHOTS = process.env.SHOTS || '';
if (SHOTS) fs.mkdirSync(SHOTS, { recursive: true });
const url = (node, hash = '') => `http://127.0.0.1:${WS_BASE + node}/v1/contract/web/${ID}/${hash ? '#' + hash : ''}`;

const Y3N1 = 'Yes 3 · No 1 · Not counted 0 · 4 members';
const Y2N2 = 'Yes 2 · No 2 · Not counted 0 · 4 members';
const T = 90000;
const log = (m) => console.log(`[${new Date().toISOString().slice(11, 19)}] ${m}`);
const check = (cond, msg) => { if (!cond) throw new Error(msg); };

const errors = {};
const pages = {};
const browser = await chromium.launch({ headless: true });

async function open(name, node, hash = '') {
  const ctx = await browser.newContext({
    viewport: { width: 1280, height: 900 },
    colorScheme: 'light',
    permissions: ['clipboard-read', 'clipboard-write'],
  });
  const page = await ctx.newPage();
  errors[name] = [];
  pages[name] = page;
  page.on('console', (m) => { if (m.type() === 'error') errors[name].push(`console: ${m.text()}`); });
  page.on('pageerror', (e) => errors[name].push(`pageerror: ${e}`));
  const u = { name, node, ctx, page, app: page.frameLocator('iframe#app') };
  u.t = (id) => u.app.getByTestId(id);
  await page.goto(url(node, hash));
  await u.app.locator('h1').first().waitFor({ timeout: T });
  return u;
}

async function shot(u, name, { full = false, keepScroll = false } = {}) {
  if (!SHOTS) return;
  if (!keepScroll) await u.app.locator('body').evaluate(() => window.scrollTo(0, 0));
  await u.page.waitForTimeout(400);
  await u.page.screenshot({ path: `${SHOTS}/${name}.png`, fullPage: full });
}

/** Desktop light and dark, then phone width (360 px) light and dark, full page. */
async function groupShots(u, tag) {
  if (!SHOTS) return;
  for (const scheme of ['light', 'dark']) {
    await u.page.emulateMedia({ colorScheme: scheme });
    await shot(u, `${tag}-${u.name.toLowerCase()}-${scheme}`);
  }
  if (u.name !== 'Carol') { await u.page.emulateMedia({ colorScheme: 'light' }); return; }
  // The app fills the window (it scrolls inside a frame), so a tall window shows the whole page.
  await u.page.setViewportSize({ width: 360, height: 2300 });
  for (const scheme of ['light', 'dark']) {
    await u.page.emulateMedia({ colorScheme: scheme });
    await shot(u, `${tag}-${u.name.toLowerCase()}-phone-${scheme}`);
  }
  await u.page.setViewportSize({ width: 1280, height: 900 });
  await u.page.emulateMedia({ colorScheme: 'light' });
}

async function resultIs(users, text) {
  for (const u of users) {
    await u.t('result-line').filter({ hasText: text }).waitFor({ timeout: T });
    const txt = (await u.t('result-line').textContent()).trim();
    check(txt === text, `${u.name} sees "${txt}", expected "${text}"`);
  }
}

async function newestSelected(u, title) {
  const item = u.t('proposal-item').filter({ hasText: title });
  await item.waitFor({ timeout: T });
  await u.t('selected-proposal').filter({ hasText: title }).waitFor({ timeout: T });
  check((await item.getAttribute('aria-selected')) === 'true', `${u.name}: the newest proposal is not selected by default`);
}

async function runMain() {
  const GROUP = 'Weekend plans ' + Date.now().toString(36);
  const U = {};
  for (const [name, node] of [['Alice', 1], ['Bob', 2], ['Carol', 3], ['Dave', 4]]) U[name] = await open(name, node);
  const four = Object.values(U);
  const { Alice, Bob, Carol, Dave } = U;
  log('all four pages loaded');
  await shot(Carol, '00-home');

  const startGroup = async (name) => {
    await Carol.t('group-name').fill(name);
    await Carol.t('owner-name').fill('Carol');
    await Carol.t('start-group').click();
    await Carol.t('group-title').filter({ hasText: name }).waitFor({ timeout: T });
    await Carol.t('copy-group-link').click();
    await Carol.t('copy-group-link').filter({ hasText: 'Copied' }).waitFor({ timeout: 10000 });
    const link = await Carol.page.evaluate(() => navigator.clipboard.readText());
    check(/^[1-9A-HJ-NP-Za-km-z]{60,}$/.test(link), 'bad group link: ' + link);
    return link;
  };
  const joinByLink = async (u, link, name) => {
    await u.t('join-link').fill(link);
    await u.t('join-name').fill(name);
    await u.t('join-preview').waitFor({ timeout: T });
    await u.t('join-group').click();
    await u.t('waiting').waitFor({ timeout: T });
    const code = (await u.t('join-code').textContent()).trim();
    check(code.startsWith('ldjoin2-'), 'bad join code ' + code);
    return code;
  };

  // 1. Carol starts a decoy group first (Dave's code for it is used later to test the wrong-group refusal), then the real one.
  const decoyLink = await startGroup('Decoy club');
  const daveDecoyCode = await joinByLink(Dave, decoyLink, 'Dave');
  await Dave.t('back').click();
  await Carol.t('back').click();
  const link = await startGroup(GROUP);
  log('Carol started the group; link ' + link.slice(0, 12) + '...');
  check((await Carol.t('invite-note').textContent()).includes('Paste it under Add a member'), 'owner invite note');
  await shot(Carol, '01-new-group');

  // 2. Alice, Bob and Dave join through the link.
  const codes = {};
  for (const n of ['Alice', 'Bob', 'Dave']) codes[n] = await joinByLink(U[n], link, n);
  log('Alice, Bob and Dave are waiting with join codes');
  const waitingText = await Alice.t('waiting').textContent();
  check(waitingText.includes('You’ve asked to join') && waitingText.includes('You can close this page'), 'waiting screen wording');
  await Alice.t('proposals').waitFor({ timeout: T }); // the read-only group is shown below the code
  await shot(Alice, '02-waiting');

  // 3. Carol admits them by pasting their codes. A repeat and a code for another group are refused.
  const admit = async (n) => {
    await Carol.t('join-code-input').fill(codes[n]);
    await Carol.t('add-preview').waitFor({ timeout: 10000 });
    const pv = await Carol.t('add-preview').textContent();
    check(pv.includes(n), `preview does not name ${n}: ${pv}`);
    await Carol.t('add-member-submit').click();
    await Carol.t('member-row').filter({ hasText: n }).first().waitFor({ timeout: T });
    // The form clears itself once the change is saved; wait for that before typing the next code.
    for (let i = 0; i < 100 && (await Carol.t('join-code-input').inputValue()) !== ''; i++) await Carol.page.waitForTimeout(100);
    check((await Carol.t('join-code-input').inputValue()) === '', 'the add-member form did not clear after adding ' + n);
  };
  await admit('Alice');
  await admit('Bob');
  await Carol.t('join-code-input').fill(daveDecoyCode);
  await Carol.t('add-problem').filter({ hasText: 'made for another group' }).waitFor({ timeout: 10000 });
  check(await Carol.t('add-member-submit').isDisabled(), 'a code made for another group must be refused');
  await admit('Dave');
  await Carol.t('join-code-input').fill(codes.Alice);
  await Carol.t('add-problem').filter({ hasText: 'already a member' }).waitFor({ timeout: 10000 });
  check(await Carol.t('add-member-submit').isDisabled(), 're-adding a member must be refused');
  await Carol.t('join-code-input').fill('');
  log('Carol admitted everyone; a repeated code and a code for another group are refused');
  for (const n of ['Alice', 'Bob', 'Dave']) await U[n].t('group-title').waitFor({ timeout: T });
  log('all four pages are in the group view');

  // 4. Carol proposes; everyone sees it selected without clicking.
  await Carol.t('new-proposal').click();
  await Carol.t('proposal-title').fill('Hike on Saturday');
  await Carol.t('proposal-body').fill('Meet at the trailhead at 9am if the weather holds.');
  await Carol.t('submit-proposal').click();
  for (const u of four) await newestSelected(u, 'Hike on Saturday');
  log('everyone sees the proposal, selected by default');
  await shot(Alice, '03-proposal-no-votes');

  // 5. Alice -> Bob, Bob -> Carol, Carol Yes, Dave No.
  await Alice.t('change-rep').click();
  await Alice.t('rep-Bob').click();
  await Alice.t('representative-text').filter({ hasText: 'Bob' }).waitFor({ timeout: T });
  await Bob.t('change-rep').click();
  await Bob.t('rep-Carol').click();
  await Bob.t('representative-text').filter({ hasText: 'Carol' }).waitFor({ timeout: T });
  await Carol.t('vote-Yes').click();
  await Dave.t('vote-No').click();
  await resultIs(four, Y3N1);
  log(`all four pages show: ${Y3N1}`);

  const sentence = async (u) => (await u.t('vote-sentence').textContent()).trim();
  const aliceS = await sentence(Alice);
  check(aliceS === 'Your vote goes to Bob, then Carol, who voted Yes.', 'Alice: ' + aliceS);
  const carolS = await sentence(Carol);
  check(carolS === 'You voted Yes yourself. Your vote counts 3 times: yours, Alice\'s and Bob\'s.', 'Carol: ' + carolS);
  const carolRow = (await Carol.t('member-row').filter({ hasText: 'Alice' }).first().textContent()).trim();
  check(carolRow.includes('Their vote went to Carol (Yes)'), 'Alice row: ' + carolRow);
  const carolSelf = (await Carol.app.locator('[data-testid=member-row][data-name=Carol]').textContent()).trim();
  check(carolSelf.includes('Counts 3 votes: own + Alice, Bob') && carolSelf.includes('(started the group)'), 'Carol row: ' + carolSelf);
  check((await Carol.t('vote-withdraw').textContent()).includes('Take my vote back'), 'withdraw label');
  check((await Alice.t('vote-withdraw').textContent()).includes('Let Bob decide instead'), 'withdraw label with a representative');
  check(await Alice.t('vote-withdraw').isDisabled() && (await Alice.t('withdraw-hint').count()) === 1, 'withdraw explained when disabled');
  for (const u of four) {
    const carolNode = u.app.locator('[data-testid=node][data-name=Carol]');
    check((await carolNode.getAttribute('data-kind')) === 'direct-yes', 'Carol node kind');
    check((await carolNode.getAttribute('data-weight')) === '3', 'Carol weight');
    const yes = await u.app.locator('[data-testid=arrow][data-style=yes]').count();
    check(yes === 2, `${u.name}: expected 2 yes arrows, saw ${yes}`);
  }
  await groupShots(Carol, '04-step1');
  await groupShots(Alice, '04-step1');

  // 6. Alice votes No herself.
  await Alice.t('vote-No').click();
  await resultIs(four, Y2N2);
  log(`all four pages show: ${Y2N2}`);
  const s2 = await sentence(Alice);
  check(s2 === 'You voted No yourself. This overrides your delegation to Bob for this proposal.', 'Alice override: ' + s2);
  for (const u of four) {
    const n = await u.app.locator('[data-testid=arrow][data-style=overridden]').count();
    check(n === 1, `${u.name}: expected 1 overridden arrow, saw ${n}`);
    const sub = await u.app.locator('[data-testid=node][data-name=Alice] .ld-sub').textContent();
    check(sub.includes('own vote'), `${u.name}: Alice's sub-label is "${sub}"`);
  }
  await groupShots(Carol, '05-step2');
  await groupShots(Alice, '05-step2');

  // 7. Reload: the group comes back from the delegate and the contract.
  await Bob.page.reload();
  await Bob.t('your-groups').waitFor({ timeout: T });
  await Bob.t('your-groups').getByRole('button').filter({ hasText: GROUP }).click();
  await Bob.t('group-title').waitFor({ timeout: T });
  await Bob.t('result-line').filter({ hasText: Y2N2 }).waitFor({ timeout: T });
  log('after a reload Bob sees the group again with ' + Y2N2);

  // 8. A non-member opens the link and lands on the watch-only view.
  // Node 1 would not do: the identity delegate lives in the node, so a browser on node 1 IS Alice.
  // The gateway (node 0) holds no member's key.
  const Eve = await open('Eve', 0, link);
  await Eve.t('watch-banner').waitFor({ timeout: T });
  await Eve.t('result-line').filter({ hasText: Y2N2 }).waitFor({ timeout: T });
  check((await Eve.t('watch-banner').textContent()).includes('You are watching this group. Votes and delegations are public to anyone with the link.'), 'watch banner');
  for (const id of ['vote-Yes', 'vote-No', 'change-rep', 'new-proposal', 'add-member', 'copy-group-link']) {
    check((await Eve.t(id).count()) === 0, `watch-only view must not show ${id}`);
  }
  check((await Eve.t('group-title').textContent()).includes(GROUP), 'watch title');
  await shot(Eve, '06-watch-only');
  log('a non-member sees the group read-only with ' + Y2N2);

  // 8b. A link pasted into the address bar while the app is open switches to that group.
  await Eve.page.evaluate((h) => { location.hash = h; }, decoyLink);
  await Eve.t('group-title').filter({ hasText: 'Decoy club' }).waitFor({ timeout: T });
  await Eve.t('watch-banner').waitFor({ timeout: T });
  await Eve.page.evaluate((h) => { location.hash = h; }, link);
  await Eve.t('group-title').filter({ hasText: GROUP }).waitFor({ timeout: T });
  log('a new link in the address bar opens that group');

  // 9. Eve joins from the watch view; Carol admits her.
  await Eve.t('watch-join').click();
  await Eve.t('watch-join-name').fill('Eve');
  await Eve.t('watch-join-submit').click();
  await Eve.t('waiting').waitFor({ timeout: T });
  const eveCode = (await Eve.t('join-code').textContent()).trim();
  codes.Eve = eveCode;
  await admit('Eve');
  await Eve.t('group-title').waitFor({ timeout: T });
  await Eve.t('change-rep').waitFor({ timeout: T });
  log('Eve joined from the watch view and was admitted');

  // 10. A group with a loop and an unresolved member. Alice -> Dave; Dave picks Alice and is warned first.
  await Carol.t('new-proposal').click();
  await Carol.t('proposal-title').fill('Build a bike lane');
  await Carol.t('submit-proposal').click();
  for (const u of [...four, Eve]) await newestSelected(u, 'Build a bike lane');
  await Carol.t('vote-Yes').click();
  await Alice.t('change-rep').click();
  await Alice.t('rep-Dave').click();
  await Alice.t('representative-text').filter({ hasText: 'Dave' }).waitFor({ timeout: T });
  await Dave.t('change-rep').click();
  await Dave.t('rep-Alice').getByTestId('loop-warning').waitFor({ timeout: T });
  check((await Dave.t('rep-Alice').getByTestId('loop-warning').textContent()).includes('Alice already lets you vote for them: this makes a loop'), 'loop warning text');
  await Dave.t('rep-choices').scrollIntoViewIfNeeded();
  await shot(Dave, '08-picker-loop-warning', { keepScroll: true });
  await Dave.t('rep-Alice').click();
  await Dave.t('loop-confirm').waitFor({ timeout: 10000 });
  await Dave.t('loop-confirm-yes').click();
  await Dave.t('representative-text').filter({ hasText: 'Alice' }).waitFor({ timeout: T });
  const Y2LOOP = 'Yes 2 · No 0 · Not counted 3 · 5 members';
  await resultIs([...four, Eve], Y2LOOP);
  for (const u of [...four, Eve]) {
    const sub = async (n) => (await u.app.locator(`[data-testid=node][data-name=${n}] .ld-sub`).textContent()).trim();
    check((await sub('Alice')) === 'loop' && (await sub('Dave')) === 'loop', `${u.name}: loop labels`);
    check((await sub('Eve')) === 'no vote yet', `${u.name}: Eve label`);
    check((await u.app.locator('[data-testid=arrow][data-style=cycle]').count()) === 2, `${u.name}: expected 2 loop arrows`);
    check((await u.t('legend').textContent()).includes('Part of a loop'), `${u.name}: legend names the loop`);
  }
  const daveS = await sentence(Dave);
  check(daveS.includes('loop back to you') && daveS.includes('Vote yourself, or pick someone else.'), 'Dave: ' + daveS);
  check((await sentence(Eve)) === "You haven't voted on this yet.", 'Eve sentence');
  log(`a loop and an unresolved member: ${Y2LOOP}`);
  await groupShots(Carol, '07-loop');
}

async function runDemo() {
  const link = process.env.LD_E2E_LINK;
  check(link, 'set LD_E2E_LINK to the demo group link');
  const Watcher = await open('Watcher', 1, link);
  await Watcher.t('watch-banner').waitFor({ timeout: T });
  await Watcher.t('group-title').filter({ hasText: 'Neighbourhood garden' }).waitFor({ timeout: T });
  await Watcher.t('result-line').filter({ hasText: Y2N2 }).waitFor({ timeout: T });
  for (const n of ['Alice', 'Bob', 'Carol', 'Dave']) {
    await Watcher.app.locator(`[data-testid=member-row][data-name=${n}]`).waitFor({ timeout: T });
  }
  check((await Watcher.t('vote-Yes').count()) === 0, 'watch-only view must not offer a vote');
  await shot(Watcher, 'demo-watch-only');
  log('the demo group opens read-only on a browser with no identity: ' + Y2N2);
}

try {
  if (MODE === 'demo') await runDemo(); else await runMain();
} catch (e) {
  log('FAILED: ' + (e && e.stack || e));
  process.exitCode = 1;
  // What each page looked like at the moment of failure.
  const failDir = process.env.LD_E2E_FAIL_DIR || SHOTS || '.';
  fs.mkdirSync(failDir, { recursive: true });
  for (const [name, p] of Object.entries(pages)) {
    try { await p.screenshot({ path: `${failDir}/failure-${name}.png` }); } catch (_) { /* page may be gone */ }
  }
}

let bad = 0;
for (const [n, list] of Object.entries(errors)) {
  log(`${n}: ${list.length} console/page errors`);
  for (const l of list) { console.log('   ' + l); bad++; }
}
if (bad) process.exitCode = 1;
await browser.close();
log(process.exitCode ? 'RESULT: FAIL' : 'RESULT: PASS');
