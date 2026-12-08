// Chromium checks of the board date filter (ac:aceprcla): the schema filter field due_date shows a
// from and a to date input, a date change writes range to the board link and narrows the list at
// every level, and a board link with range fills the inputs.
const {test} = require('node:test');
const assert = require('node:assert/strict');
const {fixture} = require('./board_fixture.cjs');

const types = {
  requirement: {title: 'Requirements', role: 'requirement', status: 'children', root: true, parents: []},
  task: {title: 'Tasks', role: 'task', status: 'none', parents: ['requirement']},
};

// ac:aceprcla
// test:otxpnzp2
test('the_board_filters_a_date_field_from_one_day_to_another_day', async () => {
  const f = await fixture(types);
  try {
    await f.save('requirement:r', 'Paid access');
    // The field start has no _date suffix: its values other than "" are days, so it is a date field too.
    for (const [id, due, start] of [['t08', '2026-12-08', '2026-12-01'], ['t09', '2026-12-09', ''], ['t15', '2026-12-15', '']]) {
      await f.command({op: 'save_object', kind: 'task', id, revision: 0, parent: 'requirement:r',
        data: {title: 'Task ' + id, owner: 'owner', due_date: due, start}, reason: 'Plan the task'});
    }
    const tree = await f.api('/tree');
    await f.command({op: 'set_tree_schema', revision: tree.current_revision, filters: ['due_date', 'start'],
      reason: 'Offer the due date filter'}, f.live.owner);
    const board = f.live.root + '/?workspace=' + encodeURIComponent(f.live.ws);
    // The rows are the top object cards of the filtered list.
    const rows = () => [...document.querySelectorAll('#tree .common-object[data-object-address]')]
      .filter(row => row.checkVisibility() && !row.parentElement.closest('.common-object'))
      .map(row => row.dataset.objectAddress).sort();
    const shows = async (wanted, step) => {
      await f.page.waitForFunction(`JSON.stringify((${rows})()) === ${JSON.stringify(JSON.stringify(wanted))}`)
        .catch(async () => assert.fail(step + ': ' + JSON.stringify(await f.page.evaluate(`(${rows})()`))));
    };
    const link = () => f.page.evaluate(() => new URLSearchParams(location.search).get('range'));
    await f.page.goto(board);
    const from = f.page.getByLabel('Filter due_date from'), to = f.page.getByLabel('Filter due_date to');
    await from.waitFor();
    assert.equal(await from.getAttribute('type'), 'date');
    assert.equal(await to.getAttribute('type'), 'date');
    assert.equal(await f.page.locator('select[name="data.due_date"]').count(), 0, 'a date field has no drop-down');
    assert.equal(await f.page.getByLabel('Filter start from').getAttribute('type'), 'date');
    assert.equal(await f.page.locator('select[name="data.start"]').count(), 0, 'start has no drop-down');
    await from.fill('2026-12-09');
    await shows(['task:t09', 'task:t15'], 'from 2026-12-09');
    assert.deepEqual(JSON.parse(await link()), {due_date: {gte: '2026-12-09'}});
    await to.fill('2026-12-09');
    await shows(['task:t09'], 'from and to 2026-12-09');
    assert.deepEqual(JSON.parse(await link()), {due_date: {gte: '2026-12-09', lte: '2026-12-09'}});
    await from.fill('');
    await to.fill('');
    await f.page.waitForFunction(() => !new URLSearchParams(location.search).has('range'));
    // A board link with range fills the inputs.
    await f.page.goto(board + '&range=' + encodeURIComponent(JSON.stringify({due_date: {lte: '2026-12-08'}})));
    await shows(['task:t08'], 'link to 2026-12-08');
    assert.equal(await f.page.getByLabel('Filter due_date to').inputValue(), '2026-12-08');
    assert.equal(await f.page.getByLabel('Filter due_date from').inputValue(), '');
    assert.ok(await f.page.locator('.link-filters').isHidden(), 'the inputs show the whole link range');
    // A bound that no input shows stays in the filter and in the line of the other link filters.
    await f.page.goto(board + '&range=' + encodeURIComponent(JSON.stringify({due_date: {lt: '2026-12-15'}})));
    await shows(['task:t08', 'task:t09'], 'link lt 2026-12-15');
    assert.match(await f.page.locator('.link-filters').textContent(), /^range = \{"due_date":\{"lt":"2026-12-15"\}\}$/);
    await f.page.getByLabel('Filter due_date from').fill('2026-12-09');
    await shows(['task:t09'], 'lt 2026-12-15 and from 2026-12-09');
    assert.deepEqual(JSON.parse(await link()), {due_date: {lt: '2026-12-15', gte: '2026-12-09'}});
  } finally { await f.close(); }
});
