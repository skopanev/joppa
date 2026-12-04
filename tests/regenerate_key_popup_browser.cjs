// Chromium checks of ac:syaz6uaq: Regenerate read key and Regenerate write key in Settings
// open modal dialog#key-confirm-dialog before rotating the active key.
const {test} = require('node:test');
const assert = require('node:assert/strict');
const {fixture} = require('./board_fixture.cjs');

const READ_SECRET = /^jpr_[0-9a-f]{64}$/;
const WRITE_SECRET = /^jpt_[0-9a-f]{64}$/;

async function createWorkspace(f, title) {
  const root = f.live.root;
  const created = await f.page.context().request.post(
    root + '/api/workspaces',
    {headers: {Origin: root}, data: {title}},
  );
  assert.equal(created.status(), 200, await created.text());
  return f.track((await created.json()).id);
}

const dataStatus = async (root, key) => (await fetch(root + '/api/data', {
  method: 'POST',
  headers: {'Authorization': 'Bearer ' + key, 'Content-Type': 'application/json'},
  body: '{}',
})).status;

const mcpStatus = async (root, key) => (await fetch(root + '/mcp', {
  method: 'POST',
  headers: {'Authorization': 'Bearer ' + key, 'Content-Type': 'application/json'},
  body: JSON.stringify({jsonrpc: '2.0', id: 1, method: 'ping'}),
})).status;

// ac:syaz6uaq
// test:nqlnbrbq
test('Confirming in the popup rotates the read key and the write key at 1280 px and 390 px width and revokes the previous secrets', async () => {
  const f = await fixture({box: {title: 'Boxes', role: 'document', status: 'none', root: true, parents: []}});
  try {
    const root = f.live.root, page = f.page;
    const w1 = await createWorkspace(f, 'Key popup nominal ' + crypto.randomUUID().slice(0, 8));
    const dialog = page.locator('#key-confirm-dialog');

    for (const [width, height] of [[1280, 900], [390, 844]]) {
      await page.setViewportSize({width, height});
      assert.equal((await page.goto(root + '/settings?workspace=' + encodeURIComponent(w1))).status(), 200);
      await page.locator('#read-key-create').waitFor({state: 'visible', timeout: 15000});

      await page.locator('#read-key-create').click();
      await page.locator('#read-key-value').waitFor({state: 'visible', timeout: 15000});
      assert.equal(await dialog.isVisible(), false);
      const r1 = (await page.locator('#read-key-value').textContent()).trim();
      assert.match(r1, READ_SECRET);
      assert.equal(await dataStatus(root, r1), 200);

      await page.locator('#write-key-create').click();
      await page.locator('#write-key-value').waitFor({state: 'visible', timeout: 15000});
      assert.equal(await dialog.isVisible(), false);
      const k1 = (await page.locator('#write-key-value').textContent()).trim();
      assert.match(k1, WRITE_SECRET);
      assert.equal(await mcpStatus(root, k1), 200);

      await page.locator('#read-key-regenerate').click();
      await page.locator('#key-confirm-dialog[open]').waitFor({state: 'visible', timeout: 15000});
      assert.equal(await page.locator('#key-confirm-title').textContent(), 'Regenerate read key?');
      assert.equal(
        await page.locator('#key-confirm-text').textContent(),
        'If you regenerate the read key, the current read key stops working at once.',
      );
      assert.equal(await page.locator('#key-confirm-accept').textContent(), 'Regenerate read key');
      assert.equal(await page.locator('#key-confirm-cancel').textContent(), 'Cancel');
      assert.equal(await dialog.evaluate(el => getComputedStyle(el).borderRadius), '0px');
      assert.equal(await dataStatus(root, r1), 200);

      await page.locator('#key-confirm-accept').click();
      await page.waitForFunction(prev => {
        const text = document.getElementById('read-key-value')?.textContent?.trim() || '';
        return text.length > 0 && text !== prev;
      }, r1, {timeout: 15000});
      assert.equal(await dialog.isVisible(), false);
      const r2 = (await page.locator('#read-key-value').textContent()).trim();
      assert.match(r2, READ_SECRET);
      assert.equal(await dataStatus(root, r1), 401);
      assert.equal(await dataStatus(root, r2), 200);

      await page.locator('#write-key-regenerate').click();
      await page.locator('#key-confirm-dialog[open]').waitFor({state: 'visible', timeout: 15000});
      assert.equal(await page.locator('#key-confirm-title').textContent(), 'Regenerate write key?');
      assert.equal(
        await page.locator('#key-confirm-text').textContent(),
        'If you regenerate the write key, the current write key stops working at once.',
      );
      assert.equal(await page.locator('#key-confirm-accept').textContent(), 'Regenerate write key');
      assert.equal(await mcpStatus(root, k1), 200);

      await page.locator('#key-confirm-accept').click();
      await page.waitForFunction(prev => {
        const text = document.getElementById('write-key-value')?.textContent?.trim() || '';
        return text.length > 0 && text !== prev;
      }, k1, {timeout: 15000});
      assert.equal(await dialog.isVisible(), false);
      const k2 = (await page.locator('#write-key-value').textContent()).trim();
      assert.match(k2, WRITE_SECRET);
      assert.equal(await mcpStatus(root, k1), 401);
      assert.equal(await mcpStatus(root, k2), 200);

      await page.locator('#read-key-revoke').click();
      await page.locator('#read-key-create').waitFor({state: 'visible', timeout: 15000});
      await page.locator('#write-key-revoke').click();
      await page.locator('#write-key-create').waitFor({state: 'visible', timeout: 15000});
    }
  } finally { await f.close(); }
});

// ac:syaz6uaq
// test:uuhkr4jv
test('Cancelling or pressing Escape in the regenerate popup keeps the existing read key and write key active with HTTP 200', async () => {
  const f = await fixture({box: {title: 'Boxes', role: 'document', status: 'none', root: true, parents: []}});
  try {
    const root = f.live.root, page = f.page;
    const suffix = crypto.randomUUID().slice(0, 8);
    const w1 = await createWorkspace(f, 'Key popup cancel one ' + suffix);
    const w2 = await createWorkspace(f, 'Key popup cancel two ' + suffix);

    assert.equal((await page.goto(root + '/settings?workspace=' + encodeURIComponent(w1))).status(), 200);
    await page.locator('#read-key-create').waitFor({state: 'visible', timeout: 15000});

    await page.locator('#read-key-create').click();
    await page.locator('#read-key-value').waitFor({state: 'visible', timeout: 15000});
    const r1 = (await page.locator('#read-key-value').textContent()).trim();

    await page.locator('#write-key-create').click();
    await page.locator('#write-key-value').waitFor({state: 'visible', timeout: 15000});
    const k1 = (await page.locator('#write-key-value').textContent()).trim();

    let keyPosts = 0;
    page.on('request', req => {
      if (req.method() === 'POST' && /\/(read-key|write-key)$/.test(new URL(req.url()).pathname)) {
        keyPosts += 1;
      }
    });

    await page.locator('#read-key-regenerate').click();
    await page.locator('#key-confirm-dialog[open]').waitFor({state: 'visible', timeout: 15000});
    await page.locator('#key-confirm-cancel').click();
    await page.waitForFunction(() => !document.getElementById('key-confirm-dialog').open);
    assert.equal(keyPosts, 0);
    assert.equal(await dataStatus(root, r1), 200);

    await page.locator('#read-key-regenerate').click();
    await page.locator('#key-confirm-dialog[open]').waitFor({state: 'visible', timeout: 15000});
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => !document.getElementById('key-confirm-dialog').open);
    assert.equal(keyPosts, 0);
    assert.equal(await dataStatus(root, r1), 200);

    await page.locator('#write-key-regenerate').click();
    await page.locator('#key-confirm-dialog[open]').waitFor({state: 'visible', timeout: 15000});
    await page.locator('#key-confirm-cancel').click();
    await page.waitForFunction(() => !document.getElementById('key-confirm-dialog').open);
    assert.equal(keyPosts, 0);
    assert.equal(await mcpStatus(root, k1), 200);

    await page.locator('#write-key-regenerate').click();
    await page.locator('#key-confirm-dialog[open]').waitFor({state: 'visible', timeout: 15000});
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => !document.getElementById('key-confirm-dialog').open);
    assert.equal(keyPosts, 0);
    assert.equal(await mcpStatus(root, k1), 200);

    await page.locator('#write-key-regenerate').click();
    await page.locator('#key-confirm-dialog[open]').waitFor({state: 'visible', timeout: 15000});
    await page.getByLabel('Workspace', {exact: true}).selectOption(w2);
    await page.waitForFunction(() => !document.getElementById('key-confirm-dialog').open);
    assert.equal(keyPosts, 0);
    assert.equal(await mcpStatus(root, k1), 200);
  } finally { await f.close(); }
});
