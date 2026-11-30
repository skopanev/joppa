// Chromium checks of ac:gt8pzfij: the Web Board root Inbox tab lists newest unprocessed items
// first, groups unprocessed before processed newest first when All is checked, and preserves
// plain API and MCP Inbox address order when order is omitted.
const {test} = require('node:test');
const assert = require('node:assert/strict');
const {fixture} = require('./board_fixture.cjs');

const INBOX_TYPES = {
  note: {title: 'Inbox', role: 'document', root: true, inbox: true, status: 'none', parents: []},
};

/// Create one Inbox note with explicit process `status` and a distinct creation timestamp.
async function saveNote(f, id, status, delayMs = 5) {
  await f.command({
    op: 'save_object', kind: 'note', id, revision: 0, parent: null,
    data: {title: 'Signal ' + id, owner: 'owner', body: 'Fixture text', status},
    reason: 'Create Inbox fixture item',
  });
  if (delayMs > 0) await new Promise(resolve => setTimeout(resolve, delayMs));
}

/// Seed the 4-item Inbox fixture in exact sequence: z (processed), a, m (unprocessed), p (processed).
async function seedFourNotes(f) {
  for (const [id, status] of [
    ['z', 'processed'],
    ['a', 'unprocessed'],
    ['m', 'unprocessed'],
    ['p', 'processed'],
  ]) {
    await saveNote(f, id, status, 5);
  }
}

/// Open the board on the root Inbox tab and wait until `#collection-note .note-items` is attached.
async function openInbox(f) {
  assert.equal((await f.page.goto(f.live.root + '/?workspace=' + encodeURIComponent(f.live.ws))).status(), 200);
  await f.page.waitForFunction(() => Boolean(
    document.querySelector('#collection-note .note-items')
    || [...document.querySelectorAll('[role="tab"]')].some(el => el.textContent?.trim() === 'Inbox')
  ), null, {timeout: 15000});
  const tab = f.page.getByRole('tab', {name: 'Inbox'});
  if ((await tab.count()) > 0 && (await tab.getAttribute('aria-selected')) !== 'true') {
    await tab.click();
  }
  await f.page.locator('#collection-note .note-items').waitFor({state: 'attached', timeout: 15000});
}

/// Read outermost card addresses inside `#collection-note .note-items` in top-to-bottom DOM order.
async function readCards(page) {
  return page.evaluate(() => {
    const box = document.querySelector('#collection-note .note-items');
    if (!box) return [];
    return [...box.querySelectorAll('[data-object-address]')]
      .filter(el => !el.parentElement?.closest('#collection-note .note-items [data-object-address]'))
      .map(el => el.dataset.objectAddress);
  });
}

/// Wait for `#collection-note .note-items` to match `expected` and verify top-to-bottom visual geometry.
async function expectCards(page, expected) {
  await page.waitForFunction(want => {
    const box = document.querySelector('#collection-note .note-items');
    if (!box) return false;
    const got = [...box.querySelectorAll('[data-object-address]')]
      .filter(el => !el.parentElement?.closest('#collection-note .note-items [data-object-address]'))
      .map(el => el.dataset.objectAddress);
    return got.length === want.length && got.every((v, i) => v === want[i]);
  }, expected, {timeout: 10000}).catch(() => {});
  const actual = await readCards(page);
  assert.deepEqual(actual, expected);
  if (actual.length >= 2) {
    const tops = await page.evaluate(() => {
      const box = document.querySelector('#collection-note .note-items');
      return [...box.querySelectorAll('[data-object-address]')]
        .filter(el => !el.parentElement?.closest('#collection-note .note-items [data-object-address]'))
        .map(el => el.getBoundingClientRect().top);
    });
    for (let i = 1; i < tops.length; i++) {
      assert.ok(tops[i - 1] <= tops[i], 'expected top-to-bottom card order: ' + JSON.stringify(tops));
    }
  }
}

const itemAddress = item => item.address || (item.document.kind + ':' + item.document.id);

// ac:gt8pzfij
// test:ys21v8rp
test('inbox-newest-first: root Inbox tab with All unchecked lists unprocessed notes newest first', async () => {
  const f = await fixture(INBOX_TYPES);
  try {
    await seedFourNotes(f);
    await openInbox(f);
    const allCheckbox = f.page.locator('#collection-note .note-all input[type="checkbox"]');
    await allCheckbox.waitFor({state: 'visible', timeout: 10000});
    assert.equal(await allCheckbox.isChecked(), false);
    await expectCards(f.page, ['note:m', 'note:a']);
  } finally { await f.close(); }
});

// ac:gt8pzfij
// test:247jz44y
test('inbox-newest-first: All checkbox groups unprocessed before processed newest first and Load more keeps newest-first order', async () => {
  const f = await fixture(INBOX_TYPES);
  try {
    await seedFourNotes(f);
    await openInbox(f);
    await expectCards(f.page, ['note:m', 'note:a']);

    const allCheckbox = f.page.locator('#collection-note .note-all input[type="checkbox"]');
    await allCheckbox.waitFor({state: 'visible', timeout: 10000});
    await allCheckbox.check();
    await expectCards(f.page, ['note:m', 'note:a', 'note:p', 'note:z']);

    await allCheckbox.uncheck();
    await expectCards(f.page, ['note:m', 'note:a']);
  } finally { await f.close(); }

  const f2 = await fixture(INBOX_TYPES);
  try {
    const ids = Array.from({length: 27}, (_, i) => 'n' + String(i + 1).padStart(2, '0'));
    for (const id of ids) await saveNote(f2, id, 'unprocessed', 3);
    const newestAll = [...ids].reverse().map(id => 'note:' + id);
    const firstPage = newestAll.slice(0, 25);

    await openInbox(f2);
    await expectCards(f2.page, firstPage);

    const loadMore = f2.page.locator('#collection-note').getByRole('button', {name: /Load more/i});
    await loadMore.waitFor({state: 'visible', timeout: 10000});
    await loadMore.click();
    await expectCards(f2.page, newestAll);
  } finally { await f2.close(); }
});

// ac:gt8pzfij
// test:pvnmg073
test('inbox-newest-first: plain object list reads without order keep Inbox address order', async () => {
  const f = await fixture(INBOX_TYPES);
  try {
    await seedFourNotes(f);
    assert.equal((await f.page.goto(f.live.root + '/?workspace=' + encodeURIComponent(f.live.ws))).status(), 200);

    const expected = ['note:a', 'note:m', 'note:p', 'note:z'];
    const apiAll = await f.api('/objects?parent=*&kind=note');
    assert.deepEqual((apiAll.items || apiAll).map(itemAddress), expected);

    const browserRead = await f.page.evaluate(async ws => {
      const res = await fetch('/api/workspaces/' + encodeURIComponent(ws) + '/objects?parent=*&kind=note');
      return [res.status, await res.json()];
    }, f.live.ws);
    assert.equal(browserRead[0], 200);
    assert.deepEqual((browserRead[1].items || browserRead[1]).map(itemAddress), expected);

    const page1 = await f.api('/objects?parent=*&kind=note&limit=2');
    assert.deepEqual(page1.items.map(itemAddress), ['note:a', 'note:m']);
    assert.ok(page1.next_cursor, 'expected next_cursor on page 1');
    const page2 = await f.api('/objects?parent=*&kind=note&limit=2&cursor=' + encodeURIComponent(page1.next_cursor));
    assert.deepEqual(page2.items.map(itemAddress), ['note:p', 'note:z']);

    const mcpAll = await f.mcp('joppa_objects', {parent: '*', kind: 'note'});
    assert.deepEqual((mcpAll.items || mcpAll).map(itemAddress), expected);
  } finally { await f.close(); }
});
