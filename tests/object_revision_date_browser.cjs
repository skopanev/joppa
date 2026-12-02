// Chromium checks of ac:gwipc4uz: object properties display the formatted revision date
// eventDate(document.at) between Revision <N> and Owner: <owner> across the preview pane,
// inline row properties, the single-object page, and the Revisions dialog.
const {test} = require('node:test');
const assert = require('node:assert/strict');
const {spawnSync} = require('node:child_process');
const {fixture} = require('./board_fixture.cjs');

const TYPES = {
  domain: {title: 'Domain', role: 'group', root: true, status: 'none', parents: []},
};

/// Format a stored Joppa timestamp with the same en-GB rule as eventDate in src/board/format.js.
function expectedEventDate(value) {
  const normalized = value
    .replace(' ', 'T')
    .replace(/(\.\d{3})\d+/, '$1')
    .replace(/([+-]\d{2})$/, '$1:00');
  const date = new Date(normalized);
  assert.equal(Number.isNaN(date.getTime()), false, 'expected valid timestamp: ' + value);
  return new Intl.DateTimeFormat('en-GB', {
    day: 'numeric', month: 'short', year: 'numeric', hour: '2-digit', minute: '2-digit',
  }).format(date);
}

/// Run an isolated SQL update on the test database for historical or missing timestamp cases.
function execSql(sql) {
  const res = spawnSync(
    'psql',
    [process.env.JOPPA_TEST_DATABASE_URL, '-v', 'ON_ERROR_STOP=1', '-q', '-c', sql],
    {encoding: 'utf8'},
  );
  assert.equal(res.status, 0, res.stderr);
}

/// Seed domain:X at revision 1 (backdated to 9 Nov 2026 14:30 UTC) and revision 2 (live timestamp).
async function seedTwoRevisionObject(f) {
  assert.match(f.live.ws, /^[a-z0-9-]+$/);
  await f.command({
    op: 'save_object', kind: 'domain', id: 'X', revision: 0, parent: null,
    data: {title: 'Payments v1', owner: 'owner', body: 'First body'},
    reason: 'Create initial object revision',
  });
  await f.command({
    op: 'save_object', kind: 'domain', id: 'X', revision: 1, parent: null,
    data: {title: 'Payments v2', owner: 'owner', body: 'Second body'},
    reason: 'Update object to revision 2',
  });
  const t1Raw = '2026-11-09 14:30:45.123456+00';
  execSql(
    `UPDATE joppa.object_revisions SET document = jsonb_set(document, '{at}', to_jsonb('${t1Raw}'::text)) `
    + `WHERE workspace = '${f.live.ws}' AND address = 'domain:X' AND revision = 1`,
  );
  const rev1 = await f.api('/objects?address=domain:X&revision=1');
  const rev2 = await f.api('/objects?address=domain:X');
  const t1 = expectedEventDate(rev1.document.at);
  const t2 = expectedEventDate(rev2.document.at);
  assert.notEqual(t1, t2, 'expected distinct formatted dates for revision 1 and revision 2');
  return {t1, t2};
}

// ac:gwipc4uz
// test:an407fsi
test('Opening an object at revision 2 in the preview pane and at 390 px width shows revision 2 with its date before the owner', async () => {
  const f = await fixture(TYPES);
  try {
    const {t2} = await seedTwoRevisionObject(f);
    await f.page.goto(f.live.root + '/?workspace=' + encodeURIComponent(f.live.ws));

    const row = f.page.locator('#tree .common-object[data-object-address="domain:X"]');
    const pane = f.page.locator('#preview');
    await row.waitFor({state: 'visible', timeout: 15000});
    await row.locator(':scope > summary').click({position: {x: 4, y: 4}});
    await pane.locator('.preview-title').filter({hasText: 'Payments v2'}).waitFor({state: 'visible', timeout: 15000});

    const previewSpans = await pane.locator('.object-meta > span').allInnerTexts();
    assert.deepEqual(previewSpans.slice(0, 3), ['Revision 2', t2, 'Owner: owner']);

    await f.page.setViewportSize({width: 390, height: 844});
    await f.page.goto(f.live.root + '/?workspace=' + encodeURIComponent(f.live.ws));
    await row.waitFor({state: 'visible', timeout: 15000});
    await row.locator(':scope > summary .fields-button').click();
    const inlineMeta = row.locator(':scope > .object-body > .object-details > .object-meta');
    await inlineMeta.waitFor({state: 'visible', timeout: 15000});

    const inlineSpans = await inlineMeta.locator(':scope > span').allInnerTexts();
    assert.deepEqual(inlineSpans.slice(0, 3), ['Revision 2', t2, 'Owner: owner']);
  } finally { await f.close(); }
});

// ac:gwipc4uz
// test:bv2mltif
test('Opening an object with 2 revisions on the object page and in the revisions dialog switches between the revision 2 date and the revision 1 date', async () => {
  const f = await fixture(TYPES);
  try {
    const {t1, t2} = await seedTwoRevisionObject(f);
    const base = f.live.root + '/?workspace=' + encodeURIComponent(f.live.ws);

    await f.page.goto(base + '&object=domain:X');
    const card2 = f.page.locator('.object-page .common-object[data-object-address="domain:X"]');
    await card2.waitFor({state: 'visible', timeout: 15000});
    await card2.locator(':scope > summary .fields-button').click();
    await card2.locator(':scope > .object-body > .object-details > .object-meta').waitFor({state: 'visible', timeout: 15000});
    assert.deepEqual(
      (await card2.locator(':scope > .object-body > .object-details > .object-meta > span').allInnerTexts()).slice(0, 3),
      ['Revision 2', t2, 'Owner: owner'],
    );

    await f.page.goto(base + '&object=domain:X&revision=1');
    const card1 = f.page.locator('.object-page .common-object[data-object-address="domain:X"]');
    await card1.waitFor({state: 'visible', timeout: 15000});
    await card1.locator(':scope > summary .fields-button').click();
    await card1.locator(':scope > .object-body > .object-details > .object-meta').waitFor({state: 'visible', timeout: 15000});
    assert.deepEqual(
      (await card1.locator(':scope > .object-body > .object-details > .object-meta > span').allInnerTexts()).slice(0, 3),
      ['Revision 1', t1, 'Owner: owner'],
    );

    await f.page.goto(base);
    const row = f.page.locator('#tree .common-object[data-object-address="domain:X"]');
    await row.waitFor({state: 'visible', timeout: 15000});
    await row.locator(':scope > summary .history-button').click();

    const dialog = f.page.locator('dialog.notes-dialog[open]');
    await dialog.waitFor({state: 'visible', timeout: 15000});
    assert.deepEqual(
      (await dialog.locator('.object-meta > span').allInnerTexts()).slice(0, 3),
      ['Revision 2', t2, 'Owner: owner'],
    );

    const picker = dialog.locator('select[aria-label="Object revision"]');
    await picker.selectOption('1');
    await dialog.locator('.object-meta > span').first().filter({hasText: 'Revision 1'}).waitFor({state: 'visible', timeout: 15000});
    assert.deepEqual(
      (await dialog.locator('.object-meta > span').allInnerTexts()).slice(0, 3),
      ['Revision 1', t1, 'Owner: owner'],
    );

    await picker.selectOption('2');
    await dialog.locator('.object-meta > span').first().filter({hasText: 'Revision 2'}).waitFor({state: 'visible', timeout: 15000});
    assert.deepEqual(
      (await dialog.locator('.object-meta > span').allInnerTexts()).slice(0, 3),
      ['Revision 2', t2, 'Owner: owner'],
    );
  } finally { await f.close(); }
});

// ac:gwipc4uz
// test:iqls2mwf
test('Opening an object at revision 1 without a timestamp shows revision 1 and the owner with no date between them', async () => {
  const f = await fixture(TYPES);
  try {
    assert.match(f.live.ws, /^[a-z0-9-]+$/);
    await f.save('domain:Y', 'Legacy Missing Date');
    await f.save('domain:Z', 'Legacy Blank Date');
    execSql(
      `UPDATE joppa.objects SET document = document - 'at' WHERE workspace = '${f.live.ws}' AND address = 'domain:Y'; `
      + `UPDATE joppa.objects SET document = jsonb_set(document, '{at}', '""'::jsonb) WHERE workspace = '${f.live.ws}' AND address = 'domain:Z';`,
    );

    await f.page.goto(f.live.root + '/?workspace=' + encodeURIComponent(f.live.ws));
    const pane = f.page.locator('#preview');

    const rowY = f.page.locator('#tree .common-object[data-object-address="domain:Y"]');
    await rowY.waitFor({state: 'visible', timeout: 15000});
    await rowY.locator(':scope > summary').click({position: {x: 4, y: 4}});
    await pane.locator('.preview-title').filter({hasText: 'Legacy Missing Date'}).waitFor({state: 'visible', timeout: 15000});
    assert.deepEqual(await pane.locator('.object-meta > span').allInnerTexts(), ['Revision 1', 'Owner: owner']);

    const rowZ = f.page.locator('#tree .common-object[data-object-address="domain:Z"]');
    await rowZ.locator(':scope > summary').click({position: {x: 4, y: 4}});
    await pane.locator('.preview-title').filter({hasText: 'Legacy Blank Date'}).waitFor({state: 'visible', timeout: 15000});
    assert.deepEqual(await pane.locator('.object-meta > span').allInnerTexts(), ['Revision 1', 'Owner: owner']);
  } finally { await f.close(); }
});
