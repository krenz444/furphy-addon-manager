import { test, expect, type Page } from '@playwright/test';

type MockHook = {
  __furphyMock: {
    setGameActive(active: boolean): void;
    setSetting(key: string, value: unknown): void;
    getSettings(): Record<string, unknown>;
    readonly settingsUpdates: Array<{ key: string; value: unknown }>;
    emitBackgroundJob(
      kind?: string,
      flavour?: string | null,
      delayMs?: number,
      options?: { updated?: number; reloadNeeded?: boolean },
    ): Promise<unknown>;
  };
};

async function openSettings(page: Page) {
  const settingsNavBtn = page.locator('.sidebar-nav button').filter({ hasText: 'Settings' });
  await expect(settingsNavBtn).toBeVisible();
  await settingsNavBtn.click();
  await expect(page.locator('.settings-view')).toBeVisible();
}

test.describe('Always-on background updates and game-running behavior', () => {
  test('shows 15m and 30m interval options with 30m default, persists 15m via update_settings, and displays always-on helper text', async ({ page }) => {
    await page.goto('/?mock=1');
    await expect(page.locator('.app-layout')).toBeVisible();

    await openSettings(page);

    const intervalSelect = page.locator('#interval-select');
    await expect(intervalSelect).toBeVisible();
    await expect(intervalSelect).toHaveValue('30');

    const optionValues = await intervalSelect.locator('option').evaluateAll((opts) =>
      opts.map((opt) => (opt as HTMLOptionElement).value),
    );
    expect(optionValues).toEqual(['15', '30', '60', '120', '240', '480', '1440']);

    await expect(intervalSelect.locator('option[value="15"]')).toHaveText('Every 15 minutes');
    await expect(intervalSelect.locator('option[value="30"]')).toHaveText('Every 30 minutes (default)');

    const helperNote = page.locator('[data-testid="background-updates-note"]');
    await expect(helperNote).toBeVisible();
    await expect(helperNote).toContainText('automatically at all times');
    await expect(helperNote).toContainText('while this window is open');
    await expect(helperNote).toContainText('World of Warcraft is running');
    await expect(helperNote).not.toContainText('/reload');

    await intervalSelect.selectOption('15');
    await expect(intervalSelect).toHaveValue('15');

    await expect
      .poll(async () => {
        return page.evaluate(() => {
          const hook = (window as unknown as MockHook).__furphyMock;
          return hook.settingsUpdates.some(
            (u) => u.key === 'backgroundIntervalMinutes' && u.value === 15,
          );
        });
      })
      .toBe(true);

    // Navigate away and back to confirm persisted value reloads cleanly
    await page.locator('.sidebar-nav button').filter({ hasText: 'My Addons' }).click();
    await openSettings(page);
    await expect(page.locator('#interval-select')).toHaveValue('15');
  });

  test('preserves non-standard persisted intervals safely in the check interval select', async ({ page }) => {
    await page.goto('/?mock=1');
    await expect(page.locator('.app-layout')).toBeVisible();

    await page.evaluate(() => {
      (window as unknown as MockHook).__furphyMock.setSetting('backgroundIntervalMinutes', 45);
    });

    await openSettings(page);

    const intervalSelect = page.locator('#interval-select');
    await expect(intervalSelect).toBeVisible();
    await expect(intervalSelect).toHaveValue('45');
    await expect(intervalSelect.locator('option[value="45"]')).toHaveText('Every 45 minutes (custom)');
  });

  test('keeps Check for updates and Update all enabled while WoW is running, while keeping WTF restore blocked', async ({ page }) => {
    await page.goto('/?mock=1');
    await expect(page.locator('.app-layout')).toBeVisible();
    await expect(page.locator('.addon-row').first()).toBeVisible();

    // Turn on game-active state and trigger a flavour refresh via sidebar flavour tab
    await page.evaluate(() => {
      (window as unknown as MockHook).__furphyMock.setGameActive(true);
    });
    await page.locator('.flavour-btn').filter({ hasText: 'Retail' }).click();

    await expect(page.locator('.game-active-badge')).toContainText('WoW Running');

    const checkBtn = page.locator('.btn-check');
    await expect(checkBtn).toBeVisible();
    await expect(checkBtn).toBeEnabled();
    await expect(checkBtn).toHaveAttribute('aria-disabled', 'false');

    const updateAllBtn = page.locator('.btn-update-all');
    await expect(updateAllBtn).toBeVisible();
    await expect(updateAllBtn).toBeEnabled();

    // Update all runs cleanly even while WoW is active
    await updateAllBtn.click();
    await expect(page.locator('.toast.toast-success')).toContainText('All addons updated successfully.');

    // WTF restore must stay blocked while WoW runs (ADR-314)
    await openSettings(page);
    const panel = page.locator('[data-testid="wtf-backup-panel"]');
    if (!(await panel.isVisible())) {
      await page.locator('.advanced-toggle').click();
    }
    await expect(panel).toBeVisible();
    await expect(page.locator('[data-testid="wtf-wow-running-warning"]')).toBeVisible();
    await expect(page.locator('[data-testid="wtf-wow-running-warning"]')).toContainText(
      'Restore cannot proceed while World of Warcraft is running',
    );
    await expect(page.locator('[data-testid="btn-wtf-restore"]').first()).toBeDisabled();
  });

  test('shows concise auto-update toast without any /reload toast when a background update-all-flavours updates addons, and stays quiet when 0 updated', async ({ page }) => {
    await page.goto('/?mock=1');
    await expect(page.locator('.app-layout')).toBeVisible();
    await expect(page.locator('.addon-row').first()).toBeVisible();

    // 0 updated -> no noisy automatic update toast
    await page.evaluate(() => {
      void (window as unknown as MockHook).__furphyMock.emitBackgroundJob(
        'update-all-flavours',
        null,
        150,
        { updated: 0, reloadNeeded: false },
      );
    });
    await expect(page.locator('section.job-status-bar')).toHaveClass(/is-done/, { timeout: 5000 });
    await expect(page.locator('.toast')).toHaveCount(0);

    // 2 updated while WoW is running -> concise summary toast only, no /reload toast
    await page.evaluate(() => {
      const hook = (window as unknown as MockHook).__furphyMock;
      hook.setGameActive(true);
      void hook.emitBackgroundJob('update-all-flavours', null, 150, {
        updated: 2,
        reloadNeeded: true,
      });
    });

    await expect(page.locator('.toast.toast-info')).toContainText('Updated 2 addons automatically.', {
      timeout: 5000,
    });
    await expect(page.locator('.toast')).toHaveCount(1);
    await expect(page.locator('.reload-toast')).toHaveCount(0);
    await expect(page.locator('.toast-container')).not.toContainText('/reload');
  });
});
