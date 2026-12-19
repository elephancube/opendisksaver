// Scan a small fixture volume, pick the fixture folder, run the Recycle Bin action as a DRY RUN
// and check that the result is "simulated" and the files are still on disk.
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { $, browser } from '@wdio/globals';
import { FIXTURE_DIR_NAME, FIXTURE_FILES } from '../lib/sandbox.mjs';

const mount = process.env.ODS_E2E_MOUNT;
const fixture = process.env.ODS_E2E_FIXTURE;
const SCAN_TIMEOUT = 120_000;

function fixtureIntact() {
  for (const [rel, text] of Object.entries(FIXTURE_FILES)) {
    const file = path.join(fixture, ...rel.split('/'));
    assert.ok(fs.existsSync(file), `fixture file is gone: ${file}`);
    assert.equal(fs.readFileSync(file, 'utf8'), text);
  }
}

describe('Recycle Bin dry run', () => {
  before(async () => {
    assert.ok(mount && fixture, 'fixture volume was not prepared by the launcher');
    // Safety gate: never go on unless the app itself says dry run is ON.
    const badge = await $('button.badge.dry');
    await badge.waitForExist({ timeout: 30_000 });
    await browser.waitUntil(async () => (await badge.getText()).trim() !== '', { timeout: 10_000 });
    const isOn = !(await badge.getAttribute('class')).split(/\s+/).includes('off');
    if (!isOn || (await badge.getText()) !== 'Dry run: ON') {
      throw new Error(`ABORT: dry-run badge is not ON ("${await badge.getText()}")`);
    }
  });

  it('scans the fixture volume and shows the fixture folder in the tree', async () => {
    // The volume list is a radio group; the fixture volume is a scratch drive, never C:.
    // `X:\` ends in a backslash, which CSS would read as an escape of the closing quote.
    const radio = await $(`input[name="volume"][value="${mount.replaceAll('\\', '\\\\')}"]`);
    await radio.waitForExist({ timeout: 30_000 });
    await radio.click();
    await $('button=Start scan').click();

    const tree = await $('[role="tree"]');
    await tree.waitForExist({ timeout: SCAN_TIMEOUT });
    const row = await $(`[role="treeitem"]*=${FIXTURE_DIR_NAME}`);
    await row.waitForDisplayed({ timeout: 30_000 });
  });

  it('opens the Recycle Bin preview with the dry-run banner', async () => {
    await $(`input[aria-label="Select ${FIXTURE_DIR_NAME}"]`).click();
    const open = await $('button=Move to Recycle Bin…');
    await open.waitForEnabled({ timeout: 10_000 });
    await open.click();

    const dialog = await $('[role="dialog"][aria-labelledby="action-title"]');
    await dialog.waitForDisplayed({ timeout: 30_000 });
    const banner = await dialog.$('p.dryrun');
    await banner.waitForDisplayed({ timeout: 30_000 });
    assert.match(await banner.getText(), /Dry run: nothing will be changed/);
    fixtureIntact();
  });

  it('runs the dry run: result is simulated and the files still exist', async () => {
    const dialog = await $('[role="dialog"][aria-labelledby="action-title"]');
    const run = await dialog.$('button=Run (dry run)');
    await run.waitForEnabled({ timeout: 30_000 });
    await run.click();

    const banner = await dialog.$('p.dryrun');
    await browser.waitUntil(
      async () => /Dry run: nothing was changed/.test(await banner.getText()),
      {
        timeout: 60_000,
        timeoutMsg: 'result banner did not appear',
      },
    );
    assert.equal(await dialog.$('h2').getText(), 'Result');
    const simulated = await dialog.$('tr.r-simulated');
    await simulated.waitForDisplayed();
    assert.match(await simulated.$('th').getText(), /Would be done \(dry run\)/);
    const items = Number((await (await simulated.$$('td'))[0].getText()).replace(/\D/g, ''));
    assert.ok(items > 0, 'no item was simulated');
    // A real run would use the "Done" row.
    assert.equal(await dialog.$('tr.r-succeeded').isExisting(), false);

    fixtureIntact();
  });
});
