<script lang="ts">
  import {
    invoke,
    ignoreUntrackedAddon,
    unignoreUntrackedFolder,
    listIgnoredUntracked,
    deleteUntrackedAddon,
    setFlavourInstallPath,
    resetFlavourInstallPath,
  } from '../lib/ipc';
  import ConfirmDialog from '../components/dialogs/ConfirmDialog.svelte';
  import UpdateModeSettings from '../components/settings/UpdateModeSettings.svelte';
  import WtfBackupPanel from '../components/settings/WtfBackupPanel.svelte';
  import BattlenetPanel from '../components/settings/BattlenetPanel.svelte';
  import { matchesQuery } from '../lib/settingsSearch';
  import { ZOOM_MIN, ZOOM_MAX, ZOOM_STEP } from '../lib/zoom';
  import { getZoom, setZoom, onZoomChange } from '../lib/zoomControl';
  import type { DiagnosticItem, MigrationBackup, ScannedCandidateGroup, ThemeDef, AppUpdateInfo, Flavour, WholeWtfBackup, WtfRestorePreview, JobRecord } from '../lib/types';

  interface Props {
    flavour: string;
    flavours?: Flavour[];
    currentTheme: string;
    density: 'comfortable' | 'compact';
    isGameActive?: boolean;
    onThemeChange: (theme: string) => void;
    onDensityChange: (density: 'comfortable' | 'compact') => void;
    onExportList: () => void;
    onImportList: () => void;
    onRequestUninstall: () => void;
    onToast?: (type: 'info' | 'success' | 'warning' | 'error', message: string) => void;
    onRunJob?: (req: {
      kind: string;
      flavour: string | null;
      params?: Record<string, unknown>;
      label?: string;
    }) => Promise<JobRecord>;
    onUntrackedChange?: () => void;
    onFlavoursChange?: () => void;
  }

  let {
    flavour,
    flavours = [],
    currentTheme,
    density,
    isGameActive = false,
    onThemeChange,
    onDensityChange,
    onExportList,
    onImportList,
    onRequestUninstall,
    onToast,
    onRunJob,
    onUntrackedChange,
    onFlavoursChange,
  }: Props = $props();

  let updateModes = $state<Record<string, 'auto' | 'notify'>>({});
  let wtfBackups = $state<WholeWtfBackup[]>([]);

  async function loadUpdateModes() {
    try {
      const modes = await invoke<Record<string, 'auto' | 'notify'>>('get_update_modes');
      if (modes) updateModes = modes;
    } catch {
      // ignore
    }
  }

  async function loadWtfBackups() {
    try {
      const list = await invoke<WholeWtfBackup[]>('wtf_backups_list', { flavour });
      if (list) wtfBackups = list;
    } catch {
      // ignore
    }
  }

  $effect(() => {
    loadUpdateModes();
    loadWtfBackups();
  });

  // Custom Flavour Path Management
  let editingFlavour = $state<string | null>(null);
  let editPathVal = $state<string>('');
  let isSavingPath = $state<boolean>(false);
  let pathError = $state<string | null>(null);

  async function handleSetPath(flvId: string) {
    const trimmed = editPathVal.trim();
    if (!trimmed) return;
    isSavingPath = true;
    pathError = null;
    try {
      await setFlavourInstallPath(flvId, trimmed);
      onToast?.('success', `Updated install path for ${flvId}.`);
      editingFlavour = null;
      editPathVal = '';
      onFlavoursChange?.();
    } catch (err) {
      pathError = String(err);
      onToast?.('error', `Failed to set path: ${err}`);
    } finally {
      isSavingPath = false;
    }
  }

  async function handleResetPath(flvId: string) {
    try {
      await resetFlavourInstallPath(flvId);
      onToast?.('info', `Reset install path for ${flvId} to auto-detect.`);
      onFlavoursChange?.();
    } catch (err) {
      onToast?.('error', `Failed to reset path: ${err}`);
    }
  }

  const STANDARD_INTERVAL_OPTIONS: Array<{ value: string; label: string }> = [
    { value: '15', label: 'Every 15 minutes' },
    { value: '30', label: 'Every 30 minutes (default)' },
    { value: '60', label: 'Every hour' },
    { value: '120', label: 'Every 2 hours' },
    { value: '240', label: 'Every 4 hours' },
    { value: '480', label: 'Every 8 hours' },
    { value: '1440', label: 'Once a day' },
  ];

  // Settings State
  let includeBeta = $state(false);
  let backgroundUpdates = $state(true);
  let backgroundInterval = $state('30');
  let startWithWindows = $state(false);
  let autoAppUpdate = $state(true);
  let showTestRealms = $state(false);
  let forceIpv4 = $state(false);

  let hasCustomInterval = $derived(
    backgroundInterval !== '' &&
      !STANDARD_INTERVAL_OPTIONS.some((opt) => opt.value === backgroundInterval)
  );

  // Search state (Z05)
  let searchQuery = $state('');
  let matchingSectionCount = $state(5);
  let searchInputEl = $state<HTMLInputElement | null>(null);
  let settingsViewEl = $state<HTMLDivElement | null>(null);

  let searchStatusText = $derived.by(() => {
    const q = searchQuery.trim();
    if (q === '') return '';
    if (matchingSectionCount === 0) return 'No settings match';
    return `${matchingSectionCount} sections match`;
  });

  function clearSearch() {
    searchQuery = '';
    searchInputEl?.focus();
  }

  function handleSearchKeydown(e: KeyboardEvent) {
    if (e.key === 'Escape') {
      searchQuery = '';
    }
  }

  // Zoom state (Z06)
  let currentZoom = $state(getZoom());

  $effect(() => {
    return onZoomChange((z) => {
      currentZoom = z;
    });
  });

  function handleZoomSlider(e: Event) {
    const val = Number((e.target as HTMLInputElement).value);
    setZoom(val / 100);
  }

  function handleResetZoom() {
    setZoom(1);
  }

  // Battle.net installs (Z09)
  async function handleUseBnetRoot(flvId: string, rootPath: string): Promise<void> {
    await setFlavourInstallPath(flvId, rootPath);
    onFlavoursChange?.();
  }

  // Settings search effect (Z05)
  $effect(() => {
    const q = searchQuery.trim();
    if (!settingsViewEl) return;

    const sections = Array.from(settingsViewEl.querySelectorAll<HTMLElement>('.settings-content > section[data-settings-block]'));
    const groups = Array.from(settingsViewEl.querySelectorAll<HTMLElement>('.advanced-body > [data-settings-block]'));

    if (q === '') {
      for (const section of sections) {
        section.hidden = false;
      }
      for (const group of groups) {
        group.hidden = false;
      }
      matchingSectionCount = sections.length;
      return;
    }

    for (const group of groups) {
      const match = matchesQuery(q, group.textContent || '');
      group.hidden = !match;
    }

    let visibleSections = 0;
    for (const section of sections) {
      if (section.classList.contains('advanced-section')) {
        const headerText = section.querySelector('.advanced-toggle')?.textContent || '';
        const headerMatch = matchesQuery(q, headerText);
        const hasVisibleGroups = groups.some((g) => !g.hidden);
        const match = headerMatch || hasVisibleGroups;
        section.hidden = !match;
        if (match) visibleSections++;
      } else {
        const match = matchesQuery(q, section.textContent || '');
        section.hidden = !match;
        if (match) visibleSections++;
      }
    }

    matchingSectionCount = visibleSections;
  });

  // Advanced CurseForge
  let cfAdFilter = $state(true);
  let cfSearchOnly = $state(true);

  // GitHub Token (write-only)
  let hasGithubToken = $state(false);
  let githubTokenInput = $state('');
  let githubTokenSuccess = $state<string | null>(null);

  // Untracked folders
  let untrackedGroups = $state<ScannedCandidateGroup[]>([]);
  let scanningUntracked = $state(false);
  let ignoredFolders = $state<string[]>([]);
  let showIgnored = $state(false);

  // Confirm delete dialog
  let confirmOpen = $state(false);
  let confirmTitle = $state('');
  let confirmMessage = $state('');
  let confirmAction = $state<(() => void) | null>(null);

  // Diagnostics
  let diagnostics = $state<DiagnosticItem[]>([]);
  let runningDiagnostics = $state(false);
  let diagnosticsReport = $state<string | null>(null);

  // Migration backups
  let migrationBackups = $state<MigrationBackup[]>([]);
  let loadingBackups = $state(false);

  // Advanced accordion
  let advancedOpen = $state(false);

  // App Update State
  let appUpdateInfo = $state<AppUpdateInfo | null>(null);
  let checkingAppUpdate = $state(false);
  let installingAppUpdate = $state(false);
  let updateCheckError = $state<string | null>(null);

  async function handleCheckAppUpdate() {
    checkingAppUpdate = true;
    updateCheckError = null;
    try {
      const res = await invoke<AppUpdateInfo>('app_update_check');
      appUpdateInfo = res;
    } catch (err: any) {
      updateCheckError = String(err);
    } finally {
      checkingAppUpdate = false;
    }
  }

  async function handleInstallAppUpdate() {
    installingAppUpdate = true;
    updateCheckError = null;
    try {
      await invoke('app_update_install');
    } catch (err: any) {
      updateCheckError = String(err);
      installingAppUpdate = false;
    }
  }

  // All 16 Themes definitions for the swatch grid
  const themes: ThemeDef[] = [
    { slug: 'tokyo-rain', name: 'Tokyo Rain', scheme: 'dark', swBg: '#12151f', swBg2: '#0b0d14', swAccent: '#ff5aa8', swText: '#e8ecf5' },
    { slug: 'arcane-library', name: 'Arcane Library', scheme: 'dark', swBg: '#121022', swBg2: '#0a0912', swAccent: '#88afff', swText: '#f4eedd' },
    { slug: 'vaporwave', name: 'Vaporwave', scheme: 'dark', swBg: '#1a0b2e', swBg2: '#12081f', swAccent: '#ff71ce', swText: '#f3e9ff' },
    { slug: 'lofi', name: 'Lofi', scheme: 'dark', swBg: '#1e1c1b', swBg2: '#161413', swAccent: '#ff9d5c', swText: '#eee7de' },
    { slug: 'dark', name: 'Classic Dark', scheme: 'dark', swBg: '#141416', swBg2: '#0d0d0f', swAccent: '#ff8a3d', swText: '#eeeeee' },
    { slug: 'light', name: 'Clean Light', scheme: 'light', swBg: '#ffffff', swBg2: '#f5f5f7', swAccent: '#b85400', swText: '#18181a' },
    { slug: 'terminal-green', name: 'Terminal Green', scheme: 'dark', swBg: '#091509', swBg2: '#040b04', swAccent: '#33ff33', swText: '#d8ffd8' },
    { slug: 'arctic-ice', name: 'Arctic Ice', scheme: 'dark', swBg: '#0a1622', swBg2: '#050c14', swAccent: '#6ee7ff', swText: '#e8f6ff' },
    { slug: 'art-deco-gold', name: 'Art Deco Gold', scheme: 'dark', swBg: '#14120e', swBg2: '#0d0c09', swAccent: '#f0c665', swText: '#f7f1e1' },
    { slug: 'alpine-dawn', name: 'Alpine Dawn', scheme: 'dark', swBg: '#16131c', swBg2: '#0f0c14', swAccent: '#f28b74', swText: '#f5edf2' },
    { slug: 'matcha', name: 'Matcha', scheme: 'dark', swBg: '#111713', swBg2: '#0a0f0c', swAccent: '#8ec47a', swText: '#ecf4ea' },
    { slug: 'desert-night', name: 'Desert Night', scheme: 'dark', swBg: '#1c1313', swBg2: '#130b0b', swAccent: '#f4804d', swText: '#faeee9' },
    { slug: 'brushed-steel', name: 'Brushed Steel', scheme: 'dark', swBg: '#181b20', swBg2: '#101317', swAccent: '#8fa4be', swText: '#ecf0f5' },
    { slug: 'aurora-sky', name: 'Aurora Sky', scheme: 'dark', swBg: '#08171f', swBg2: '#040e14', swAccent: '#48e5c2', swText: '#e6fbf5' },
    { slug: 'strawberry-cream', name: 'Strawberry Cream', scheme: 'light', swBg: '#ffffff', swBg2: '#fff2f4', swAccent: '#a82c48', swText: '#331c22' },
    { slug: 'snow-day', name: 'Snow Day', scheme: 'light', swBg: '#ffffff', swBg2: '#eef1f2', swAccent: '#8f5a2e', swText: '#1c2b33' },
  ];

  let initialLoaded = $state(false);

  async function loadInitialSettings() {
    try {
      const s = await invoke<Record<string, any>>('get_settings');
      if (s) {
        if (s.releaseType !== undefined) includeBeta = Number(s.releaseType) >= 2;
        else if (s.includeBeta !== undefined) includeBeta = Boolean(s.includeBeta);

        if (s.backgroundUpdates !== undefined) backgroundUpdates = Boolean(s.backgroundUpdates);
        if (s.backgroundIntervalMinutes !== undefined && s.backgroundIntervalMinutes !== null) {
          const mins = Number(s.backgroundIntervalMinutes);
          if (Number.isFinite(mins) && mins > 0) {
            backgroundInterval = String(Math.round(mins));
          }
        }
        if (s.runAtStartup !== undefined) startWithWindows = Boolean(s.runAtStartup);
        else if (s.startWithWindows !== undefined) startWithWindows = Boolean(s.startWithWindows);

        if (s.appUpdateAutoInstall !== undefined) autoAppUpdate = Boolean(s.appUpdateAutoInstall);
        if (s.showTestRealms !== undefined) showTestRealms = Boolean(s.showTestRealms);
        if (s.adFilter !== undefined) cfAdFilter = Boolean(s.adFilter);
        if (s.cfFocus !== undefined) cfSearchOnly = Boolean(s.cfFocus);
        if (s.hasGithubToken !== undefined) hasGithubToken = Boolean(s.hasGithubToken);
        if (s.forceIpv4 !== undefined) forceIpv4 = Boolean(s.forceIpv4);
        if (s.uiZoom !== undefined) currentZoom = getZoom();
      }
    } catch {
      // Mock fallback
    } finally {
      initialLoaded = true;
    }

    await scanUntracked();
  }

  function notify(type: 'info' | 'success' | 'warning' | 'error', message: string) {
    if (onToast) {
      onToast(type, message);
    }
  }

  async function updateSetting(key: string, value: any) {
    try {
      await invoke('update_settings', { key, value });
    } catch (err) {
      console.warn(`Failed persisting setting ${key}:`, err);
    }
  }

  async function loadIgnoredFolders() {
    try {
      ignoredFolders = await listIgnoredUntracked(flavour);
    } catch {
      ignoredFolders = [];
    }
  }

  async function scanUntracked() {
    scanningUntracked = true;
    try {
      await loadIgnoredFolders();
      const raw = await invoke<ScannedCandidateGroup[]>('scan_untracked', { flavour });
      const ignoredSet = new Set(ignoredFolders.map((f) => f.toLowerCase()));
      untrackedGroups = raw.filter((g) => !g.folders.some((f) => ignoredSet.has(f.toLowerCase())));
    } catch {
      untrackedGroups = [];
    } finally {
      scanningUntracked = false;
    }
  }

  async function adoptFolder(group: ScannedCandidateGroup) {
    try {
      await invoke('adopt_untracked', { flavour, candidate: group });
      await scanUntracked();
      onUntrackedChange?.();
    } catch (err) {
      console.error('Failed to adopt:', err);
    }
  }

  async function adoptAll() {
    try {
      await invoke('adopt_all_untracked', { flavour });
      await scanUntracked();
      onUntrackedChange?.();
    } catch (err) {
      console.error('Failed to adopt all:', err);
    }
  }

  async function handleIgnoreGroup(group: ScannedCandidateGroup) {
    try {
      await ignoreUntrackedAddon(flavour, group.folders);
      notify('info', `Ignored unmanaged addon '${group.name}'.`);
      await scanUntracked();
      onUntrackedChange?.();
    } catch (err) {
      notify('error', `Failed ignoring addon: ${err}`);
    }
  }

  function promptDeleteGroup(group: ScannedCandidateGroup) {
    confirmTitle = 'Delete Unmanaged Addon';
    confirmMessage = `Are you sure you want to permanently delete '${group.name}' (${group.folders.join(', ')}) from disk?`;
    confirmAction = async () => {
      confirmOpen = false;
      try {
        await deleteUntrackedAddon(flavour, group.folders);
        notify('info', `Deleted '${group.name}' from disk.`);
        await scanUntracked();
        onUntrackedChange?.();
      } catch (err) {
        notify('error', `Failed deleting unmanaged addon: ${err}`);
      }
    };
    confirmOpen = true;
  }

  async function handleUnignoreFolder(folder: string) {
    try {
      await unignoreUntrackedFolder(flavour, folder);
      notify('info', `Restored '${folder}' to untracked scanner.`);
      await scanUntracked();
      onUntrackedChange?.();
    } catch (err) {
      notify('error', `Failed unignoring folder: ${err}`);
    }
  }

  async function saveGithubToken() {
    if (!githubTokenInput.trim()) return;
    try {
      await invoke('update_settings', {
        key: 'githubToken',
        value: githubTokenInput.trim(),
      });
      hasGithubToken = true;
      githubTokenInput = '';
      githubTokenSuccess = 'Token saved securely.';
      setTimeout(() => (githubTokenSuccess = null), 4000);
    } catch (err) {
      console.error('Failed saving token:', err);
    }
  }

  async function removeGithubToken() {
    try {
      await invoke('update_settings', {
        key: 'githubToken',
        value: '',
      });
      hasGithubToken = false;
      githubTokenSuccess = 'Token removed.';
      setTimeout(() => (githubTokenSuccess = null), 4000);
    } catch (err) {
      console.error('Failed removing token:', err);
    }
  }

  async function runDiagnostics() {
    runningDiagnostics = true;
    try {
      diagnostics = await invoke<DiagnosticItem[]>('run_diagnostics');
      diagnosticsReport = diagnostics.map(d => `[${d.ok ? 'PASS' : 'FAIL'}] ${d.name}: ${d.detail}`).join('\n');
    } catch (err) {
      console.error('Diagnostics failed:', err);
    } finally {
      runningDiagnostics = false;
    }
  }

  function copyDiagnosticsReport() {
    if (diagnosticsReport) {
      navigator.clipboard.writeText(diagnosticsReport);
    }
  }

  async function openTarget(target: string) {
    try {
      await invoke('open_target', { what: target, args: [flavour] });
    } catch (err) {
      console.error('Open target failed:', err);
    }
  }

  loadInitialSettings();
</script>

<div class="settings-view" bind:this={settingsViewEl}>
  <div class="settings-content">
    <h1 class="view-title">Settings</h1>

    <!-- Search Settings (Z05) -->
    <div class="settings-search-bar">
      <label for="settings-search-input" class="settings-search-label">Search settings</label>
      <input
        id="settings-search-input"
        type="search"
        class="form-input settings-search-input"
        data-testid="settings-search"
        placeholder="Search settings"
        bind:value={searchQuery}
        bind:this={searchInputEl}
        onkeydown={handleSearchKeydown}
      />
      <div class="sr-only" role="status" aria-live="polite">
        {searchStatusText}
      </div>
    </div>

    {#if matchingSectionCount === 0 && searchQuery.trim() !== ''}
      <div class="settings-search-empty" data-testid="settings-search-empty">
        <span>No settings match "{searchQuery}".</span>
        <button type="button" class="btn-secondary btn-sm" onclick={clearSearch}>Clear</button>
      </div>
    {/if}

    <!-- 1. Updates Section -->
    <section class="settings-card" data-settings-block>
      <h2 class="card-heading">Addon Updates</h2>
      <div class="setting-row">
        <label class="toggle-control">
          <input
            type="checkbox"
            bind:checked={includeBeta}
            onchange={() => updateSetting('releaseType', includeBeta ? 2 : 1)}
          />
          <span class="toggle-text">Include beta versions for addon checks</span>
        </label>
      </div>

      <div class="setting-row">
        <label class="toggle-control">
          <input
            type="checkbox"
            bind:checked={backgroundUpdates}
            onchange={() => invoke('set_background_updates', { enabled: backgroundUpdates }).catch(() => {})}
          />
          <span class="toggle-text">Update addons automatically in the background</span>
        </label>
      </div>

      {#if backgroundUpdates}
        <div class="setting-row indent">
          <label for="interval-select" class="control-label">Check interval:</label>
          <select
            id="interval-select"
            class="form-select"
            data-testid="interval-select"
            bind:value={backgroundInterval}
            onchange={() => {
              const mins = parseInt(backgroundInterval, 10);
              if (!isNaN(mins)) {
                updateSetting('backgroundIntervalMinutes', mins);
              }
            }}
          >
            {#each STANDARD_INTERVAL_OPTIONS as opt (opt.value)}
              <option value={opt.value}>{opt.label}</option>
            {/each}
            {#if hasCustomInterval}
              <option value={backgroundInterval}>Every {backgroundInterval} minutes (custom)</option>
            {/if}
          </select>
        </div>
      {/if}

      <p class="setting-desc bg-updates-note" data-testid="background-updates-note">
        When enabled, Furphy checks for and installs addon updates automatically at all times, even while this window is open or World of Warcraft is running. Type <code class="inline-code">/reload</code> in-game to apply updated addons.
      </p>

      <div class="setting-row">
        <label class="toggle-control">
          <input
            type="checkbox"
            bind:checked={startWithWindows}
            onchange={() => {
              if (startWithWindows) {
                invoke('autostart_enable').catch(() => {});
                backgroundUpdates = true;
                invoke('set_background_updates', { enabled: true }).catch(() => {});
              } else {
                invoke('autostart_disable').catch(() => {});
              }
            }}
          />
          <span class="toggle-text">Start Furphy with Windows (in system tray)</span>
        </label>
      </div>

      <UpdateModeSettings
        {flavours}
        {updateModes}
        onChangeMode={async (flvId, mode) => {
          updateModes[flvId] = mode;
          try {
            await invoke('set_update_mode', { flavour: flvId, update_mode: mode });
            onToast?.('info', `Update mode for ${flvId} set to ${mode}`);
          } catch (err) {
            onToast?.('error', `Failed to set update mode: ${err}`);
          }
        }}
      />
    </section>

    <!-- 2. App Updates Section -->
    <section class="settings-card" data-settings-block>
      <h2 class="card-heading">Furphy App Updates</h2>
      <div class="setting-row">
        <label class="toggle-control">
          <input
            type="checkbox"
            bind:checked={autoAppUpdate}
            onchange={() => updateSetting('appUpdateAutoInstall', autoAppUpdate)}
          />
          <span class="toggle-text">Install Furphy app updates automatically</span>
        </label>
      </div>
      <div class="setting-actions">
        <button
          type="button"
          class="btn-secondary"
          disabled={checkingAppUpdate}
          onclick={handleCheckAppUpdate}
        >
          {checkingAppUpdate ? 'Checking for updates...' : 'Check for updates now'}
        </button>
      </div>

      {#if appUpdateInfo}
        <div class="app-update-status-panel">
          {#if appUpdateInfo.has_update}
            <div class="update-found-msg">
              <strong>Version {appUpdateInfo.update_version} is available.</strong>
            </div>
            {#if appUpdateInfo.release_notes}
              <div class="update-notes-box">
                <pre>{appUpdateInfo.release_notes}</pre>
              </div>
            {/if}
            <div class="setting-actions" style="margin-top: 8px;">
              <button
                type="button"
                class="btn-primary"
                disabled={installingAppUpdate}
                onclick={handleInstallAppUpdate}
              >
                {installingAppUpdate ? 'Installing...' : 'Install now'}
              </button>
            </div>
          {:else}
            <div class="up-to-date-msg">
              Furphy Addon Manager is up to date (current: v{appUpdateInfo.current_version}).
            </div>
          {/if}
        </div>
      {/if}

      {#if updateCheckError}
        <div class="error-banner" style="margin-top: 8px;">
          {updateCheckError}
        </div>
      {/if}
    </section>

    <!-- 3. Appearance: Density & 16-Theme Grid -->
    <section class="settings-card" data-settings-block>
      <h2 class="card-heading">Appearance</h2>

      <!-- Interface size (Zoom) -->
      <div class="zoom-setting-section">
        <span class="control-label">Interface size</span>
        <div class="zoom-control-row">
          <input
            type="range"
            class="zoom-range-input"
            data-testid="zoom-slider"
            aria-label="Interface size"
            min={Math.round(ZOOM_MIN * 100)}
            max={Math.round(ZOOM_MAX * 100)}
            step={Math.round(ZOOM_STEP * 100)}
            value={Math.round(currentZoom * 100)}
            oninput={handleZoomSlider}
          />
          <span class="zoom-value-label font-mono" data-testid="zoom-value">{Math.round(currentZoom * 100)}%</span>
          <button
            type="button"
            class="btn-secondary btn-sm"
            data-testid="zoom-reset"
            onclick={handleResetZoom}
          >
            Reset
          </button>
        </div>
        <p class="setting-desc">Ctrl and + or -, Ctrl and 0 resets</p>
      </div>

      <div class="setting-row">
        <span class="control-label">Table Spacing:</span>
        <div class="segmented-control">
          <button
            type="button"
            class="segment-btn"
            class:active={density === 'comfortable'}
            onclick={() => onDensityChange('comfortable')}
          >
            Comfortable
          </button>
          <button
            type="button"
            class="segment-btn"
            class:active={density === 'compact'}
            onclick={() => onDensityChange('compact')}
          >
            Compact
          </button>
        </div>
      </div>

      <div class="theme-selection">
        <div class="control-label theme-label">Theme Palette (16 Custom Styles):</div>
        <div class="theme-grid" role="radiogroup" aria-label="Theme selection">
          {#each themes as t (t.slug)}
            <button
              type="button"
              role="radio"
              aria-checked={currentTheme === t.slug}
              class="theme-swatch-card"
              class:selected={currentTheme === t.slug}
              onclick={() => onThemeChange(t.slug)}
              title={t.name}
            >
              <div class="swatch-preview" style:background={t.swBg}>
                <div class="swatch-bar" style:background={t.swBg2}></div>
                <div class="swatch-accent" style:background={t.swAccent}></div>
                <div class="swatch-text" style:color={t.swText}>Aa</div>
              </div>
              <span class="swatch-name">{t.name}</span>
            </button>
          {/each}
        </div>
      </div>
    </section>

    <!-- 4. Addons Furphy isn't managing yet -->
    <section class="settings-card" data-settings-block>
      <div class="card-header-row">
        <div>
          <h2 class="card-heading">Addons Furphy Isn’t Managing Yet</h2>
          <p class="card-subtitle">
            Unmanaged folders discovered in your World of Warcraft AddOns directory.
          </p>
        </div>
        <div class="header-btns">
          <button type="button" class="btn-secondary" onclick={scanUntracked} disabled={scanningUntracked}>
            {scanningUntracked ? 'Scanning…' : 'Scan AddOns Folder'}
          </button>
          {#if untrackedGroups.length > 0}
            <button type="button" class="btn-accent" onclick={adoptAll}>
              Manage All ({untrackedGroups.length})
            </button>
          {/if}
        </div>
      </div>

      {#if untrackedGroups.length === 0}
        <div class="empty-untracked">
          <span>All AddOns in {flavour} are tracked or recognized.</span>
        </div>
      {:else}
        <div class="untracked-list">
          {#each untrackedGroups as group (group.name)}
            <div class="untracked-item">
              <div class="untracked-info">
                <span class="untracked-name">{group.name}</span>
                {#if group.version}
                  <span class="untracked-ver font-mono">v{group.version}</span>
                {/if}
                <span class="untracked-folders font-mono">
                  {group.folders.join(', ')}
                </span>
              </div>
              <div class="untracked-actions">
                <button
                  type="button"
                  class="btn-sm btn-accent"
                  onclick={() => adoptFolder(group)}
                  title="Adopt and manage '{group.name}' in Furphy"
                >
                  Manage
                </button>
                <button
                  type="button"
                  class="btn-sm btn-secondary"
                  onclick={() => handleIgnoreGroup(group)}
                  title="Ignore unmanaged addon '{group.name}'"
                >
                  Ignore
                </button>
                <button
                  type="button"
                  class="btn-sm btn-danger"
                  onclick={() => promptDeleteGroup(group)}
                  title="Permanently delete '{group.name}' from disk"
                >
                  Delete
                </button>
              </div>
            </div>
          {/each}
        </div>
      {/if}

      <!-- Ignored Unmanaged Addons Accordion -->
      <div class="ignored-untracked-section">
        <button
          type="button"
          class="ignored-untracked-toggle"
          onclick={() => (showIgnored = !showIgnored)}
          aria-expanded={showIgnored}
        >
          <span class="toggle-icon">{showIgnored ? '▼' : '►'}</span>
          <span class="ignored-untracked-heading">Ignored Unmanaged Addons ({ignoredFolders.length})</span>
        </button>

        {#if showIgnored}
          <div class="ignored-untracked-body">
            {#if ignoredFolders.length === 0}
              <p class="empty-ignored-text">No unmanaged addons are currently ignored.</p>
            {:else}
              <div class="ignored-untracked-list">
                {#each ignoredFolders as folder (folder)}
                  <div class="ignored-untracked-item">
                    <span class="ignored-folder-name font-mono">{folder}</span>
                    <button
                      type="button"
                      class="btn-sm btn-secondary"
                      onclick={() => handleUnignoreFolder(folder)}
                      title="Restore '{folder}' to untracked scanner"
                    >
                      Un-ignore
                    </button>
                  </div>
                {/each}
              </div>
            {/if}
          </div>
        {/if}
      </div>
    </section>

    <!-- 5. Advanced Accordion -->
    <section class="settings-card advanced-section" data-settings-block>
      <button
        type="button"
        class="advanced-toggle"
        onclick={() => (advancedOpen = !advancedOpen)}
        aria-expanded={advancedOpen || searchQuery.trim() !== ''}
      >
        <span class="toggle-icon">{advancedOpen || searchQuery.trim() !== '' ? '▼' : '►'}</span>
        <h2 class="card-heading advanced-title">Advanced Settings</h2>
      </button>

      <div class="advanced-body" hidden={!advancedOpen && searchQuery.trim() === ''}>
        <!-- CurseForge Pane Settings -->
        <div class="advanced-group" data-settings-block>
          <h3>CurseForge Browser Pane</h3>
          <label class="toggle-control">
            <input
              type="checkbox"
              bind:checked={cfAdFilter}
              onchange={() => updateSetting('adFilter', cfAdFilter)}
            />
            <span class="toggle-text">Filter ads and telemetry on embedded CurseForge pages</span>
          </label>
          <label class="toggle-control">
            <input
              type="checkbox"
              bind:checked={cfSearchOnly}
              onchange={() => updateSetting('cfFocus', cfSearchOnly)}
            />
            <span class="toggle-text">Focus mode: hide headers and navigation banners</span>
          </label>
        </div>

        <!-- GitHub Token -->
        <div class="advanced-group" data-settings-block>
          <h3>GitHub Addon Access Token</h3>
          <p class="setting-desc">
            Recommended to prevent GitHub API rate limits (60 requests/hr) and support private repos.
          </p>
          <div class="token-status">
            Status:
            <strong class={hasGithubToken ? 'text-success' : 'text-muted'}>
              {hasGithubToken ? 'Active token configured' : 'No token set'}
            </strong>
          </div>
          <div class="token-form">
            <input
              type="password"
              class="form-input"
              placeholder="ghp_xxxxxxxxxxxxxxxxxxxx"
              bind:value={githubTokenInput}
            />
            <button type="button" class="btn-primary" onclick={saveGithubToken}>
              Save Token
            </button>
            {#if hasGithubToken}
              <button type="button" class="btn-secondary" onclick={removeGithubToken}>
                Remove
              </button>
            {/if}
          </div>
          {#if githubTokenSuccess}
            <div class="success-notice">{githubTokenSuccess}</div>
          {/if}
        </div>

        <!-- Network (IPv4) -->
        <div class="advanced-group" data-settings-block>
          <h3>Network</h3>
          <label class="toggle-control">
            <input
              type="checkbox"
              data-testid="force-ipv4-toggle"
              bind:checked={forceIpv4}
              onchange={() => updateSetting('forceIpv4', forceIpv4)}
            />
            <span class="toggle-text">Use IPv4 only for downloads</span>
          </label>
          <p class="setting-desc">
            Turn this on if downloads time out on a network with broken IPv6. Takes effect on the next download.
          </p>
        </div>

        <!-- WoW Versions -->
        <div class="advanced-group" data-settings-block>
          <h3>World of Warcraft Versions</h3>
          <label class="toggle-control">
            <input
              type="checkbox"
              bind:checked={showTestRealms}
              onchange={() => updateSetting('showTestRealms', showTestRealms)}
            />
            <span class="toggle-text">Show test realms (PTR, XPTR, Beta clients) in version switcher</span>
          </label>
        </div>

        <!-- Game Version Install Paths -->
        <div class="advanced-group" data-settings-block>
            <h3>Game Version Install Paths</h3>
            <p class="setting-desc">
              Each World of Warcraft version can have its own decoupled installation directory. If an installation isn't detected automatically, specify its path below.
            </p>

            <div class="flavour-paths-list">
              {#each flavours as fl (fl.id)}
                <div class="flavour-path-card" class:has-custom={Boolean(fl.custom_root)}>
                  <div class="flavour-path-header">
                    <div class="flavour-title-row">
                      <span class="flavour-name">{fl.label}</span>
                      <span class="flavour-folder-badge font-mono">{fl.folder}</span>
                      {#if fl.custom_root}
                        <span class="custom-badge">Custom Path</span>
                      {:else if fl.installed}
                        <span class="auto-badge">Auto Detected</span>
                      {:else}
                        <span class="not-found-badge">Not Installed</span>
                      {/if}
                    </div>

                    <div class="flavour-card-actions">
                      <button
                        type="button"
                        class="btn-secondary btn-sm"
                        onclick={() => invoke('open_target', { what: 'wowfolder', args: [fl.id] })}
                        title="Open game directory"
                      >
                        Open Game
                      </button>
                      <button
                        type="button"
                        class="btn-secondary btn-sm"
                        onclick={() => invoke('open_target', { what: 'addons', args: [fl.id] })}
                        title="Open AddOns folder"
                      >
                        Open AddOns
                      </button>
                      {#if editingFlavour === fl.id}
                        <button
                          type="button"
                          class="btn-ghost btn-sm"
                          onclick={() => {
                            editingFlavour = null;
                            editPathVal = '';
                            pathError = null;
                          }}
                        >
                          Cancel
                        </button>
                      {:else}
                        <button
                          type="button"
                          class="btn-secondary btn-sm"
                          onclick={() => {
                            editingFlavour = fl.id;
                            editPathVal = fl.custom_root || fl.addons_path || '';
                            pathError = null;
                          }}
                        >
                          {fl.custom_root ? 'Change Path…' : 'Set Custom Path…'}
                        </button>
                        {#if fl.custom_root}
                          <button
                            type="button"
                            class="btn-ghost btn-sm text-danger"
                            onclick={() => handleResetPath(fl.id)}
                            title="Reset to default auto-detection"
                          >
                            Reset
                          </button>
                        {/if}
                      {/if}
                    </div>
                  </div>

                  {#if fl.addons_path || fl.custom_root}
                    <div class="resolved-path font-mono" title={fl.addons_path || fl.custom_root}>
                      📁 {fl.addons_path || fl.custom_root}
                    </div>
                  {/if}

                  {#if editingFlavour === fl.id}
                    <div class="flavour-path-edit-box">
                      <label for="edit-path-{fl.id}" class="control-label">
                        Enter installation folder or AddOns directory for {fl.label}:
                      </label>
                      <div class="edit-path-input-row">
                        <input
                          id="edit-path-{fl.id}"
                          type="text"
                          class="form-input"
                          placeholder="e.g. D:\Games\World of Warcraft or C:\Program Files\..."
                          bind:value={editPathVal}
                          disabled={isSavingPath}
                          onkeydown={(e) => e.key === 'Enter' && handleSetPath(fl.id)}
                        />
                        <button
                          type="button"
                          class="btn-primary"
                          disabled={isSavingPath || !editPathVal.trim()}
                          onclick={() => handleSetPath(fl.id)}
                        >
                          {isSavingPath ? 'Saving…' : 'Save'}
                        </button>
                      </div>
                      {#if pathError}
                        <div class="path-error-text">{pathError}</div>
                      {/if}
                    </div>
                  {/if}
                </div>
              {/each}
            </div>
          </div>

          <!-- Battle.net Installs -->
          <div class="advanced-group" data-settings-block>
            <BattlenetPanel {flavours} onUseRoot={handleUseBnetRoot} />
          </div>

          <!-- Common App Folders -->
          <div class="advanced-group" data-settings-block>
            <h3>App Folders & Locations</h3>
            <div class="folder-btns">
              <button type="button" class="btn-secondary" onclick={() => openTarget('datafolder')}>
                Open Data Folder
              </button>
              <button type="button" class="btn-secondary" onclick={() => openTarget('logs')}>
                Open Logs Folder
              </button>
              <button type="button" class="btn-secondary" onclick={() => openTarget('backups')}>
                Open Backups Folder
              </button>
              <button type="button" class="btn-secondary" onclick={() => openTarget('snapshots')}>
                Open WTF Snapshots
              </button>
            </div>
          </div>

          <!-- Export & Import -->
          <div class="advanced-group" data-settings-block>
            <h3>Backup & Transfer</h3>
            <WtfBackupPanel
              activeFlavour={flavours.find((f) => f.id === flavour)?.label ?? flavour}
              {isGameActive}
              backups={wtfBackups}
              onBackupNow={async () => {
                try {
                  const job = onRunJob
                    ? await onRunJob({ kind: 'backup-wtf', flavour, params: {}, label: 'WTF backup' })
                    : await invoke<JobRecord>('start_job', { kind: 'backup-wtf', flavour, params: {} });
                  if (job?.error) {
                    onToast?.('error', `WTF backup failed: ${job.error}`);
                  } else {
                    onToast?.('success', 'WTF backup initiated');
                  }
                  await loadWtfBackups();
                } catch (err) {
                  onToast?.('error', `WTF backup failed: ${err}`);
                }
              }}
              onRestorePreview={async (backupId) => {
                try {
                  return await invoke<WtfRestorePreview>('wtf_restore_preview', { backup_id: backupId });
                } catch (err) {
                  onToast?.('error', `Failed to preview restore: ${err}`);
                  return null;
                }
              }}
              onRestoreConfirm={async (backupId) => {
                try {
                  const job = onRunJob
                    ? await onRunJob({ kind: 'restore-wtf-all', flavour, params: { backup_id: backupId }, label: 'WTF restore' })
                    : await invoke<JobRecord>('start_job', { kind: 'restore-wtf-all', flavour, params: { backup_id: backupId } });
                  if (job?.error) {
                    onToast?.('error', `WTF restore failed: ${job.error}`);
                    return false;
                  }
                  onToast?.('success', 'WTF restored from the archive. It takes effect the next time the game starts.');
                  return true;
                } catch (err) {
                  onToast?.('error', `WTF restore failed: ${err}`);
                  return false;
                }
              }}
              onDeleteBackup={async (backupId) => {
                try {
                  await invoke('wtf_backup_delete', { backup_id: backupId });
                  onToast?.('info', 'WTF backup deleted');
                  await loadWtfBackups();
                } catch (err) {
                  onToast?.('error', `Failed to delete backup: ${err}`);
                }
              }}
            />
            <div class="folder-btns">
              <button type="button" class="btn-primary" onclick={onExportList}>
                Export Addon List (/2 format)
              </button>
              <button type="button" class="btn-secondary" onclick={onImportList}>
                Import Addon List…
              </button>
            </div>
          </div>

          <!-- Diagnostics -->
          <div class="advanced-group" data-settings-block>
            <h3>Diagnostics & Health</h3>
            <div class="diagnostics-bar">
              <button
                type="button"
                class="btn-secondary"
                onclick={runDiagnostics}
                disabled={runningDiagnostics}
              >
                {runningDiagnostics ? 'Running…' : 'Run Diagnostics'}
              </button>
              {#if diagnosticsReport}
                <button type="button" class="btn-secondary" onclick={copyDiagnosticsReport}>
                  Copy Report
                </button>
              {/if}
            </div>

            {#if diagnostics.length > 0}
              <div class="diagnostics-table">
                {#each diagnostics as diag (diag.name)}
                  <div class="diag-row">
                    <span class="diag-status" class:pass={diag.ok} class:fail={!diag.ok}>
                      {diag.ok ? 'PASS' : 'FAIL'}
                    </span>
                    <span class="diag-name">{diag.name}:</span>
                    <span class="diag-detail">{diag.detail}</span>
                  </div>
                {/each}
              </div>
            {/if}
          </div>

          <!-- Migration Backups -->
          <div class="advanced-group" data-settings-block>
            <h3>Upgrade Safety Backups</h3>
            <div class="folder-btns">
              <button
                type="button"
                class="btn-secondary"
                onclick={async () => {
                  migrationBackups = await invoke<MigrationBackup[]>('list_migration_backups');
                }}
              >
                Check Upgrade Copies
              </button>
              {#if migrationBackups.length > 0}
                <button
                  type="button"
                  class="btn-danger"
                  onclick={async () => {
                    await invoke('delete_migration_backups');
                    migrationBackups = [];
                  }}
                >
                  Delete Upgrade Copies
                </button>
              {/if}
            </div>
          </div>

          <!-- Danger Zone: Uninstall -->
          <div class="advanced-group danger-zone" data-settings-block>
            <h3>Uninstall</h3>
            <p class="setting-desc">
              Removes Furphy Addon Manager from your system. Your addons and SavedVariables are kept intact.
            </p>
            <button type="button" class="btn-danger" onclick={onRequestUninstall}>
              Uninstall Furphy Addon Manager…
            </button>
          </div>
        </div>
    </section>
  </div>
</div>

<ConfirmDialog
  open={confirmOpen}
  title={confirmTitle}
  message={confirmMessage}
  confirmLabel="Delete Permanently"
  isDanger={true}
  onConfirm={() => confirmAction?.()}
  onCancel={() => { confirmOpen = false; }}
/>

<style>
  [hidden] {
    display: none !important;
  }

  .settings-search-bar {
    position: sticky;
    top: -1.5rem;
    z-index: 10;
    background: var(--bg-0);
    padding: 0.5rem 0;
    display: flex;
    flex-direction: column;
    gap: 0.35rem;
  }

  .settings-search-label {
    font-size: 0.85rem;
    font-weight: 600;
    color: var(--text);
  }

  .settings-search-input {
    width: 100%;
    box-sizing: border-box;
  }

  .settings-search-empty {
    display: flex;
    align-items: center;
    justify-content: space-between;
    background: var(--bg-1);
    border: 1px dashed var(--border);
    border-radius: var(--radius-sm, 4px);
    padding: 1rem 1.25rem;
    color: var(--text-muted);
    font-size: 0.9rem;
  }

  .zoom-setting-section {
    display: flex;
    flex-direction: column;
    gap: 0.5rem;
    padding-bottom: 0.75rem;
    border-bottom: 1px solid var(--border-soft);
  }

  .zoom-control-row {
    display: flex;
    align-items: center;
    gap: 1rem;
  }

  .zoom-range-input {
    flex: 1;
    max-width: 260px;
    accent-color: var(--accent);
    cursor: pointer;
  }

  .zoom-range-input:focus-visible {
    outline: 2px solid var(--focus-ring);
    outline-offset: 2px;
  }

  .zoom-value-label {
    font-size: 0.9rem;
    font-weight: 600;
    color: var(--text);
    min-width: 48px;
  }

  .sr-only {
    position: absolute;
    width: 1px;
    height: 1px;
    padding: 0;
    margin: -1px;
    overflow: hidden;
    clip: rect(0, 0, 0, 0);
    white-space: nowrap;
    border-width: 0;
  }
  .settings-view {
    height: 100%;
    overflow-y: auto;
    padding: 1.5rem;
    box-sizing: border-box;
  }

  .settings-content {
    max-width: 800px;
    margin: 0 auto;
    display: flex;
    flex-direction: column;
    gap: 1.5rem;
  }

  .view-title {
    margin: 0;
    font-size: 1.5rem;
    font-weight: 700;
    color: var(--text);
  }

  .settings-card {
    background: var(--bg-1);
    border: 1px solid var(--border);
    border-radius: var(--radius, 8px);
    padding: 1.25rem;
    display: flex;
    flex-direction: column;
    gap: 1rem;
  }

  .card-heading {
    margin: 0;
    font-size: 1.1rem;
    font-weight: 700;
    color: var(--text);
  }

  .card-subtitle {
    margin: 0.25rem 0 0 0;
    font-size: 0.85rem;
    color: var(--text-muted);
  }

  .card-header-row {
    display: flex;
    justify-content: space-between;
    align-items: flex-start;
    gap: 1rem;
  }

  .header-btns {
    display: flex;
    gap: 0.5rem;
  }

  .setting-row {
    display: flex;
    align-items: center;
    gap: 1rem;
  }

  .setting-row.indent {
    padding-left: 1.5rem;
  }

  .control-label {
    font-size: 0.85rem;
    color: var(--text);
    font-weight: 600;
  }

  .setting-desc {
    margin: 0;
    font-size: 0.85rem;
    color: var(--text-muted);
    line-height: 1.4;
  }

  .bg-updates-note {
    padding-left: 1.5rem;
    margin-top: -0.35rem;
  }

  .inline-code {
    font-family: monospace;
    font-size: 0.8rem;
    color: var(--text);
    background: var(--bg-2);
    padding: 0.05rem 0.35rem;
    border-radius: 3px;
  }

  .toggle-control {
    display: flex;
    align-items: center;
    gap: 0.6rem;
    font-size: 0.9rem;
    color: var(--text);
    cursor: pointer;
    user-select: none;
  }

  .toggle-control input[type="checkbox"] {
    width: 16px;
    height: 16px;
    accent-color: var(--accent);
  }

  .segmented-control {
    display: flex;
    background: var(--bg-0);
    border: 1px solid var(--border);
    border-radius: var(--radius-sm, 4px);
    overflow: hidden;
  }

  .segment-btn {
    background: none;
    border: none;
    color: var(--text-muted);
    padding: 0.35rem 0.85rem;
    font-size: 0.85rem;
    cursor: pointer;
  }

  .segment-btn.active {
    background: var(--bg-3);
    color: var(--text);
    font-weight: 600;
  }

  .theme-selection {
    display: flex;
    flex-direction: column;
    gap: 0.75rem;
  }

  .theme-grid {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(160px, 1fr));
    gap: 0.75rem;
  }

  .theme-swatch-card {
    background: var(--bg-0);
    border: 1px solid var(--border);
    border-radius: var(--radius-sm, 4px);
    padding: 0.5rem;
    display: flex;
    flex-direction: column;
    gap: 0.4rem;
    cursor: pointer;
    text-align: left;
    transition: border-color var(--fast), transform var(--fast);
  }

  .theme-swatch-card:hover {
    border-color: var(--border-hover);
    transform: translateY(-1px);
  }

  .theme-swatch-card.selected {
    border-color: var(--accent);
    box-shadow: 0 0 0 1px var(--accent);
  }

  .theme-swatch-card:focus-visible {
    outline: 2px solid var(--focus-ring);
  }

  .swatch-preview {
    height: 38px;
    border-radius: 3px;
    position: relative;
    overflow: hidden;
    display: flex;
    align-items: center;
    justify-content: center;
    border: 1px solid rgba(255, 255, 255, 0.1);
  }

  .swatch-bar {
    position: absolute;
    top: 0;
    left: 0;
    right: 0;
    height: 8px;
  }

  .swatch-accent {
    position: absolute;
    bottom: 4px;
    left: 6px;
    width: 10px;
    height: 10px;
    border-radius: 50%;
  }

  .swatch-text {
    font-size: 0.75rem;
    font-weight: 700;
  }

  .swatch-name {
    font-size: 0.75rem;
    font-weight: 600;
    color: var(--text);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .empty-untracked {
    background: var(--bg-0);
    border: 1px dashed var(--border);
    border-radius: var(--radius-sm, 4px);
    padding: 1.25rem;
    text-align: center;
    color: var(--text-muted);
    font-size: 0.85rem;
  }

  .untracked-list {
    display: flex;
    flex-direction: column;
    gap: 0.5rem;
  }

  .untracked-item {
    display: flex;
    justify-content: space-between;
    align-items: center;
    background: var(--bg-0);
    border: 1px solid var(--border-soft);
    border-radius: var(--radius-sm, 4px);
    padding: 0.6rem 0.85rem;
  }

  .untracked-info {
    display: flex;
    align-items: center;
    gap: 0.5rem;
    overflow: hidden;
  }

  .untracked-name {
    font-weight: 600;
    font-size: 0.85rem;
    color: var(--text);
  }

  .untracked-ver {
    font-size: 0.75rem;
    color: var(--text-muted);
  }

  .untracked-folders {
    font-size: 0.75rem;
    color: var(--text-faint);
  }

  .untracked-actions {
    display: flex;
    align-items: center;
    gap: 0.5rem;
    flex-shrink: 0;
  }

  .ignored-untracked-section {
    margin-top: 1.25rem;
    border-top: 1px solid var(--border-soft);
    padding-top: 0.85rem;
  }

  .ignored-untracked-toggle {
    display: flex;
    align-items: center;
    gap: 0.5rem;
    background: transparent;
    border: none;
    color: var(--text-muted);
    font-size: 0.85rem;
    font-weight: 600;
    cursor: pointer;
    padding: 0.35rem 0;
    transition: color 0.15s ease;
  }

  .ignored-untracked-toggle:hover {
    color: var(--text);
  }

  .ignored-untracked-toggle:focus-visible {
    outline: 2px solid var(--focus-ring);
    outline-offset: 2px;
  }

  .ignored-untracked-body {
    margin-top: 0.6rem;
  }

  .empty-ignored-text {
    font-size: 0.8rem;
    color: var(--text-muted);
    margin: 0.25rem 0 0 0;
  }

  .ignored-untracked-list {
    display: flex;
    flex-direction: column;
    gap: 0.4rem;
  }

  .ignored-untracked-item {
    display: flex;
    justify-content: space-between;
    align-items: center;
    background: var(--bg-0);
    border: 1px solid var(--border-soft);
    border-radius: var(--radius-sm, 4px);
    padding: 0.45rem 0.75rem;
  }

  .ignored-folder-name {
    font-size: 0.8rem;
    color: var(--text);
  }

  .advanced-section {
    padding: 0;
    overflow: hidden;
  }

  .advanced-toggle {
    display: flex;
    align-items: center;
    gap: 0.6rem;
    background: var(--bg-2);
    border: none;
    width: 100%;
    padding: 1rem 1.25rem;
    cursor: pointer;
    text-align: left;
    color: var(--text);
  }

  .advanced-toggle:focus-visible {
    outline: 2px solid var(--focus-ring);
  }

  .toggle-icon {
    font-size: 0.75rem;
    color: var(--text-muted);
  }

  .advanced-body {
    padding: 1.25rem;
    display: flex;
    flex-direction: column;
    gap: 1.5rem;
    background: var(--bg-1);
    border-top: 1px solid var(--border);
  }

  .advanced-group {
    display: flex;
    flex-direction: column;
    gap: 0.65rem;
    border-bottom: 1px solid var(--border-soft);
    padding-bottom: 1.25rem;
  }

  .advanced-group:last-child {
    border-bottom: none;
    padding-bottom: 0;
  }

  .advanced-group h3 {
    margin: 0;
    font-size: 0.95rem;
    color: var(--text);
  }

  .token-status {
    font-size: 0.85rem;
    color: var(--text-muted);
  }

  .token-form {
    display: flex;
    gap: 0.5rem;
    max-width: 440px;
  }

  .folder-btns {
    display: flex;
    flex-wrap: wrap;
    gap: 0.5rem;
  }

  .diagnostics-bar {
    display: flex;
    gap: 0.5rem;
  }

  .diagnostics-table {
    background: var(--bg-0);
    border: 1px solid var(--border-soft);
    border-radius: var(--radius-sm, 4px);
    padding: 0.65rem 0.85rem;
    display: flex;
    flex-direction: column;
    gap: 0.4rem;
    font-family: monospace;
    font-size: 0.8rem;
  }

  .diag-row {
    display: flex;
    align-items: center;
    gap: 0.5rem;
  }

  .diag-status {
    font-weight: 700;
    padding: 1px 4px;
    border-radius: 3px;
    font-size: 0.7rem;
  }

  .diag-status.pass {
    background: var(--success-tint);
    color: var(--success);
  }

  .diag-status.fail {
    background: var(--danger-tint);
    color: var(--danger);
  }

  .diag-name {
    color: var(--text);
  }

  .diag-detail {
    color: var(--text-muted);
  }

  .danger-zone {
    border-left: 3px solid var(--danger);
    padding-left: 0.75rem;
  }

  .success-notice {
    color: var(--success);
    font-size: 0.8rem;
  }

  .form-input, .form-select {
    background: var(--bg-0);
    border: 1px solid var(--border);
    border-radius: var(--radius-sm, 4px);
    color: var(--text);
    padding: 0.45rem 0.65rem;
    font-size: 0.85rem;
    outline: none;
  }

  .form-input:focus-visible, .form-select:focus-visible {
    border-color: var(--focus-ring);
    outline: 2px solid var(--focus-ring);
    outline-offset: 2px;
  }

  .btn-primary, .btn-secondary, .btn-danger, .btn-accent, .btn-sm {
    border-radius: var(--radius-sm, 4px);
    font-size: 0.8rem;
    font-weight: 600;
    cursor: pointer;
    transition: background var(--fast);
  }

  .btn-primary {
    background: var(--accent);
    color: var(--accent-text);
    border: none;
    padding: 0.45rem 0.85rem;
  }

  .btn-primary:hover {
    background: var(--accent-hover);
  }

  .btn-secondary {
    background: var(--bg-3);
    color: var(--text);
    border: 1px solid var(--border);
    padding: 0.45rem 0.85rem;
  }

  .btn-secondary:hover {
    background: var(--border-hover);
  }

  .btn-danger {
    background: var(--danger);
    color: var(--danger-text);
    border: none;
    padding: 0.45rem 0.85rem;
  }

  .btn-danger:hover {
    background: var(--danger-hover);
  }

  .btn-accent {
    background: var(--accent);
    color: var(--accent-text);
    border: none;
    padding: 0.35rem 0.75rem;
  }

  .btn-sm {
    padding: 0.25rem 0.55rem;
    font-size: 0.75rem;
  }

  .text-success { color: var(--success); }
  .text-muted { color: var(--text-muted); }
  .font-mono { font-family: monospace; }

  .flavour-paths-list {
    display: flex;
    flex-direction: column;
    gap: 0.65rem;
    margin-top: 0.5rem;
  }

  .flavour-path-card {
    background: var(--bg-0);
    border: 1px solid var(--border);
    border-radius: var(--radius-sm, 4px);
    padding: 0.75rem 0.85rem;
    display: flex;
    flex-direction: column;
    gap: 0.45rem;
  }

  .flavour-path-card.has-custom {
    border-color: rgba(59, 130, 246, 0.4);
    background: rgba(59, 130, 246, 0.03);
  }

  .flavour-path-header {
    display: flex;
    justify-content: space-between;
    align-items: center;
    flex-wrap: wrap;
    gap: 0.5rem;
  }

  .flavour-title-row {
    display: flex;
    align-items: center;
    gap: 0.5rem;
  }

  .flavour-name {
    font-weight: 600;
    font-size: 0.9rem;
    color: var(--text);
  }

  .flavour-folder-badge {
    font-size: 0.75rem;
    color: var(--text-muted);
    background: var(--bg-2);
    padding: 0.1rem 0.35rem;
    border-radius: 3px;
  }

  .custom-badge {
    font-size: 0.7rem;
    font-weight: 600;
    color: var(--accent);
    background: rgba(59, 130, 246, 0.15);
    padding: 0.1rem 0.4rem;
    border-radius: 3px;
  }

  .auto-badge {
    font-size: 0.7rem;
    color: var(--success);
    background: rgba(16, 185, 129, 0.12);
    padding: 0.1rem 0.4rem;
    border-radius: 3px;
  }

  .not-found-badge {
    font-size: 0.7rem;
    color: var(--text-faint);
    background: var(--bg-2);
    padding: 0.1rem 0.4rem;
    border-radius: 3px;
  }

  .flavour-card-actions {
    display: flex;
    align-items: center;
    gap: 0.35rem;
  }

  .resolved-path {
    font-size: 0.75rem;
    color: var(--text-muted);
    background: var(--bg-1);
    padding: 0.25rem 0.5rem;
    border-radius: 3px;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .flavour-path-edit-box {
    margin-top: 0.35rem;
    padding: 0.65rem;
    background: var(--bg-2);
    border-radius: var(--radius-sm, 4px);
    display: flex;
    flex-direction: column;
    gap: 0.4rem;
  }

  .edit-path-input-row {
    display: flex;
    gap: 0.5rem;
  }

  .edit-path-input-row input {
    flex: 1;
  }

  .path-error-text {
    font-size: 0.75rem;
    color: var(--danger);
  }

  .btn-ghost {
    background: transparent;
    border: none;
    color: var(--text-muted);
    cursor: pointer;
    border-radius: var(--radius-sm, 4px);
    transition: color var(--fast);
  }

  .btn-ghost:hover {
    color: var(--text);
  }

  .text-danger {
    color: var(--danger) !important;
  }
</style>
