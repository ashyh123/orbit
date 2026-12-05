// The Settings page. The browser owns the settings and checks every change;
// this shows what it sends back. Clearing data is the exception, since only an
// extension page can ask Chromium for it.
const element = (id) => document.getElementById(id);
const CHOICE_LABELS = {
  today_archive_hours: (hours) => (hours < 48 ? `${hours} hours` : `${hours / 24} days`),
  tab_sleep_minutes: (minutes) => (minutes < 120 ? `${minutes} minutes` : `${minutes / 60} hours`),
  space_sleep_minutes: (minutes) => (minutes < 60 ? `${minutes} minutes` : `${minutes / 60} hour`),
};
let current;

const set = (key, value) => orbit.send('set', { key, value });

const option = (value, label) => {
  const choice = orbit.node('option', '', label);
  choice.value = value;
  return choice;
};

// Leaves a field alone while it is being typed in.
const fill = (field, value) => {
  if (document.activeElement !== field) field.value = value;
};

const showEngines = (settings, engines) => {
  const custom = settings.custom_engine_template;
  const names = engines.map(({ id, name }) => option(id, name));
  if (custom) names.push(option('custom', settings.custom_engine_name || 'Custom'));
  element('engine').replaceChildren(...names);
  element('engine').value = settings.search_engine;
  fill(element('custom-name'), settings.custom_engine_name);
  fill(element('custom-template'), custom);
};

const showKeywords = ({ keywords }) => {
  element('keywords').replaceChildren(...keywords.map((keyword, index) => {
    const row = orbit.node('p', 'note', `${keyword.keyword}: ${keyword.name} `);
    const remove = orbit.node('button', '', 'Remove');
    remove.onclick = () => set('keywords', keywords.filter((_, other) => other !== index));
    row.append(remove);
    return row;
  }));
};

const showAdblockAllowlist = ({ adblock_allowlist: allowlist = [] }) => {
  element('adblock-allowlist-row').hidden = allowlist.length === 0;
  element('adblock-allowlist').replaceChildren(...allowlist.map((host) => {
    const row = orbit.node('p', 'note', `${host} `);
    const remove = orbit.node('button', '', 'Remove');
    remove.onclick = () => set('adblock_allowlist', allowlist.filter((other) => other !== host));
    row.append(remove);
    return row;
  }));
};

// Links from other apps: which site opens in which space.
const showRoutes = ({ link_routes: routes }, spaces) => {
  const names = new Map(spaces.map(({ id, name }) => [id, name || 'Untitled']));
  element('routes').replaceChildren(...routes.map((route, index) => {
    const space = names.get(route.space) ?? 'a space that is gone';
    const row = orbit.node('p', 'note', `${route.site}: ${space} `);
    const remove = orbit.node('button', '', 'Remove');
    remove.onclick = () => set('link_routes', routes.filter((_, other) => other !== index));
    row.append(remove);
    return row;
  }));
  const select = element('route-space');
  const chosen = select.value;
  select.replaceChildren(...spaces.map(({ id }) => option(id, names.get(id))));
  if (names.has(Number(chosen))) select.value = chosen;
};

const showChoices = (settings, choices) => {
  for (const select of document.querySelectorAll('[data-choice]')) {
    const key = select.dataset.choice;
    const list = [option('', 'Never')];
    for (const value of choices[key]) list.push(option(value, CHOICE_LABELS[key](value)));
    select.replaceChildren(...list);
    select.value = settings[key] ?? '';
  }
};

// The app's icon: one button for each, the chosen one marked.
const showIcons = ({ app_icon: chosen }, icons) => {
  element('app-icons').replaceChildren(...icons.map(({ id, name, file }) => {
    const button = orbit.node('button');
    button.setAttribute('role', 'radio');
    button.setAttribute('aria-checked', String(id === chosen));
    const picture = orbit.node('img');
    picture.src = file;
    picture.alt = '';
    button.append(picture, orbit.node('span', '', name));
    button.onclick = () => set('app_icon', id);
    return button;
  }));
};

const showSites = (sites) => {
  element('sites-section').hidden = sites.length === 0;
  element('sites').replaceChildren(...sites.map(({ host, kind, permission, allowed }) => {
    const row = orbit.node('div', 'row');
    const about = orbit.node('div', '', host);
    about.append(orbit.node('p', 'note', `${permission}: ${allowed ? 'allowed' : 'blocked'}`));
    const forget = orbit.node('button', '', 'Forget');
    forget.onclick = () => orbit.send('site-forget', { host, kind });
    row.append(about, forget);
    return row;
  }));
};

// Agents: how to connect one, and which spaces they may use.
// How to tell an agent of it, given where `orbit` is. It is the same program
// for all of them, an MCP server run with the one word `mcp`. The config is
// the form nearly every agent reads; two have a command that writes it.
const AGENT_SETUPS = {
  config: {
    how: 'The standard form: Cursor, Claude Desktop, VS Code, Windsurf and most other agents take this in their MCP settings or config file. If there are servers there already, add orbit beside them.',
    text: (tool) => `{
  "mcpServers": {
    "orbit": {
      "command": ${JSON.stringify(tool)},
      "args": ["mcp"]
    }
  }
}`,
  },
  claude: {
    how: 'Run this once in Terminal.',
    text: (tool) => `claude mcp add orbit -- "${tool}" mcp`,
  },
  codex: {
    how: 'Run this once in Terminal.',
    text: (tool) => `codex mcp add orbit -- "${tool}" mcp`,
  },
};
let agentTool;
const showAgentSetup = () => {
  const setup = AGENT_SETUPS[element('agent-kind').value] ?? AGENT_SETUPS.config;
  element('agent-how').textContent = setup.how;
  element('agent-command').textContent = agentTool ? setup.text(agentTool) : '';
};
// The Agents tab is there only while Agents is enabled.
const showAgents = ({ agents: on }, spaces, tool, cli) => {
  agentTool = tool;
  showAgentSetup();
  showTabButton('agents', on);
  element('agent-setup').hidden = !tool;
  const cliStatus = element('agent-cli-status');
  const cliAction = element('agent-cli-action');
  if (cli?.installed) {
    const pathNote = cli.inPath ? ' (in PATH)' : ' (directory not in PATH)';
    cliStatus.textContent = `Installed at ${cli.linkPath}${pathNote}`;
    cliAction.textContent = 'Uninstall';
    cliAction.onclick = () => orbit.send('agent-cli-uninstall');
  } else {
    cliStatus.textContent = cli?.linkPath
      ? `Not installed (will link ${cli.linkPath})`
      : 'Not installed in PATH.';
    cliAction.textContent = 'Install CLI';
    cliAction.onclick = () => orbit.send('agent-cli-install');
  }
  element('agent-spaces').replaceChildren(...spaces.map(({ name }) => {
    const row = orbit.node('div', 'row');
    row.append(orbit.node('div', '', name || 'Untitled'), orbit.node('span', 'note', 'Allowed'));
    return row;
  }));
};

orbit.listen((message) => {
  if (message.openTab) {
    wantedTab = null;
    showTab(message.openTab);
    return;
  }
  if (message.import) {
    handleImportMessage(message.import);
    return;
  }
  if (message.safari) {
    handleSafariMessage(message.safari);
    return;
  }
  const { settings, choices, defaultBrowser, openAtLogin, savesPasswords, usageCounts, error, sites, spaces, agentSpaces, agentTool: tool, agentCli } = message;
  // Word of the spaces alone: one was added, renamed or removed.
  if (!settings && spaces) {
    if (current) showRoutes(current, spaces);
    updateImportSpaces(spaces);
    return;
  }
  const messageEl = element('error');
  messageEl.hidden = !error;
  messageEl.textContent = error ?? '';
  if (!settings) return;
  current = settings;
  showEngines(settings, choices.engines);
  showKeywords(settings);
  showAdblockAllowlist(settings);
  showRoutes(settings, spaces ?? []);
  updateImportSpaces(spaces ?? []);
  showChoices(settings, choices);
  showIcons(settings, choices.app_icons);
  showSites(sites ?? []);
  showAgents(settings, agentSpaces ?? [], tool, agentCli);
  for (const toggle of document.querySelectorAll('[data-setting]')) {
    toggle.checked = settings[toggle.dataset.setting];
  }
  fill(element('languages'), settings.languages.join(', '));
  element('downloads-dir').textContent = settings.downloads_dir ?? '~/Downloads';
  element('default-note').textContent = defaultBrowser
    ? '{{short_name}} is your default browser.'
    : 'Links from other apps open somewhere else.';
  element('default-browser').disabled = defaultBrowser;
  element('passwords-row').hidden = !savesPasswords;
  element('import-passwords-hint').hidden = !savesPasswords;
  // Only an official release can send them; elsewhere there is nothing to turn on.
  element('usage-row').hidden = !usageCounts;
  // Asked of macOS each time, since System Settings can change it too.
  element('open-at-login').checked = openAtLogin;
});

for (const toggle of document.querySelectorAll('[data-setting]')) {
  toggle.onchange = () => set(toggle.dataset.setting, toggle.checked);
}
for (const select of document.querySelectorAll('[data-choice]')) {
  select.onchange = () => set(select.dataset.choice, select.value ? Number(select.value) : null);
}
element('engine').onchange = () => set('search_engine', element('engine').value);
element('custom-save').onclick = () => set('custom_engine', {
  name: element('custom-name').value,
  template: element('custom-template').value,
});
element('keyword-add').onclick = () => {
  const added = {
    keyword: element('keyword-word').value,
    name: element('keyword-name').value,
    template: element('keyword-template').value,
  };
  set('keywords', [...current.keywords, added]);
  for (const id of ['keyword-word', 'keyword-name', 'keyword-template']) element(id).value = '';
};
element('route-add').onclick = () => {
  const added = { site: element('route-site').value, space: Number(element('route-space').value) };
  set('link_routes', [...current.link_routes, added]);
  element('route-site').value = '';
};
element('languages').onchange = () => {
  const tags = element('languages').value.split(',').map((tag) => tag.trim());
  set('languages', tags.filter(Boolean));
};
element('open-at-login').onchange = () => {
  orbit.send('open-at-login', { on: element('open-at-login').checked });
};
element('agent-kind').onchange = showAgentSetup;
element('agent-copy').onclick = async () => {
  await navigator.clipboard.writeText(element('agent-command').textContent);
  element('agent-copy').textContent = 'Copied';
  setTimeout(() => { element('agent-copy').textContent = 'Copy'; }, 1500);
};
element('default-browser').onclick = () => orbit.send('default-browser');
element('downloads-pick').onclick = () => orbit.send('pick-downloads');
element('passwords').onclick = () => orbit.send('passwords');
element('export').onclick = () => orbit.send('export');
element('import').onclick = () => orbit.send('import');

const whatToClear = () => {
  const on = (name) => document.querySelector(`[data-clear="${name}"]`).checked;
  const site = on('site');
  return {
    history: on('history'),
    downloads: on('history'),
    cookies: on('cookies'),
    cache: on('cache'),
    cacheStorage: site,
    fileSystems: site,
    indexedDB: site,
    localStorage: site,
    serviceWorkers: site,
    webSQL: site,
  };
};

orbit.confirmed(element('clear'), 'Really clear?', async () => {
  const hours = Number(element('clear-range').value);
  const since = hours ? Date.now() - hours * 3600000 : 0;
  const note = element('clear-note');
  try {
    await chrome.browsingData.remove({ since }, whatToClear());
    note.textContent = 'Cleared from the Main profile.';
    if (whatToClear().history) orbit.send('history-cleared', { hours });
    orbit.send('history-changed');
  } catch (error) {
    note.textContent = `Could not clear: ${error.message}`;
  }
});

// ---------------------------------------------------------------------------
// Import from another browser (Settings › Import tab)
// ---------------------------------------------------------------------------
const IMPORT_PRIORITY = ['arc', 'chrome', 'ego-lite', 'safari', 'dia', 'brave', 'edge', 'firefox', 'zen', 'custom'];
let importScanned = false;
let importRunning = false;
let importSources = [];
let importSelected = new Set();
let importCustomDirs = [];
let importShowMore = false;
let importSafariOpen = false;
let importCreatedSpaceId = null;

const importPlural = (n, one, many) => `${n} ${n === 1 ? one : many}`;
const isPngDataUrl = (icon) => typeof icon === 'string' && icon.startsWith('data:image/png;base64,');

const describeSource = (source) => {
  const parts = [];
  if (source.spaces > 0) parts.push(importPlural(source.spaces, 'space', 'spaces'));
  if (source.bookmarks > 0) parts.push(importPlural(source.bookmarks, 'bookmark', 'bookmarks'));
  if (source.history) parts.push('history');
  if (source.cookies) parts.push('cookies');
  if (source.extensions > 0) parts.push(importPlural(source.extensions, 'ext', 'ext'));
  return parts.join(' · ') || 'No data found';
};

const updateImportSpaces = (spaces) => {
  const select = element('import-placement');
  if (!select) return;
  const previous = select.value;
  const options = [
    option('current', 'Current Space'),
    option('new-space', 'New Space per profile (isolated sign-ins)'),
  ];
  for (const { id, name } of spaces) {
    options.push(option(`space:${id}`, `Existing Space: ${name || 'Untitled'}`));
  }
  select.replaceChildren(...options);
  if ([...select.options].some((o) => o.value === previous)) {
    select.value = previous;
  }
};

const updateImportButton = () => {
  const anyType = ['cookies', 'bookmarks', 'history', 'extensions']
    .some((k) => element(`import-opt-${k}`).checked);
  const count = importSelected.size;
  element('import-run-btn').disabled = importRunning || count === 0 || !anyType;
  element('import-selection-note').textContent = count > 0
    ? `${importPlural(count, 'profile', 'profiles')} selected. Your original browser is never modified.`
    : 'Your original browser is never modified.';
};

const renderImportSources = () => {
  element('import-scanning').hidden = true;
  const byKey = new Map();
  for (const source of importSources) {
    const key = source.key ?? source.browser;
    if (!byKey.has(key)) {
      byKey.set(key, {
        key,
        name: key === 'chrome' ? 'Google Chrome' : source.browser,
        icon: source.icon,
        guided: Boolean(source.guided),
        profiles: [],
      });
    }
    byKey.get(key).profiles.push(source);
  }
  const order = (b) => {
    const idx = IMPORT_PRIORITY.indexOf(b.key);
    return idx === -1 ? IMPORT_PRIORITY.length : idx;
  };
  const groups = [...byKey.values()].sort((a, b) => order(a) - order(b));
  const primary = groups.filter((g) => IMPORT_PRIORITY.includes(g.key));
  const extra = groups.filter((g) => !IMPORT_PRIORITY.includes(g.key));
  const visible = importShowMore ? [...primary, ...extra] : (primary.length ? primary : groups);

  const container = element('import-sources');
  if (visible.length === 0) {
    container.replaceChildren(orbit.node('div', 'row', 'No other browsers were found on this Mac.'));
    element('import-more-row').hidden = true;
    updateImportButton();
    return;
  }

  const nodes = visible.map((group) => {
    const wrap = orbit.node('div', 'import-browser-group');
    const head = orbit.node('div', 'import-browser-head');
    if (isPngDataUrl(group.icon)) {
      const img = orbit.node('img', 'import-browser-icon');
      img.src = group.icon;
      img.alt = '';
      head.append(img);
    } else {
      head.append(orbit.node('span', 'import-browser-initial', group.name.slice(0, 1)));
    }
    head.append(orbit.node('span', 'import-browser-name', group.name));
    if (group.guided) {
      const btn = orbit.node('button', '', importSafariOpen ? 'Hide Guide' : 'Import .zip…');
      btn.type = 'button';
      btn.onclick = () => {
        importSafariOpen = !importSafariOpen;
        element('import-safari-guide').hidden = !importSafariOpen;
        renderImportSources();
      };
      head.append(btn);
      wrap.append(head);
      return wrap;
    }
    if (group.profiles.some((p) => p.permissionDenied)) {
      head.append(orbit.node('span', 'badge', 'Permission needed'));
      const btn = orbit.node('button', '', 'Open Privacy Settings…');
      btn.type = 'button';
      btn.onclick = () => orbit.send('import-open-privacy');
      head.append(btn);
      wrap.append(head);
      const hint = orbit.node('div', 'import-profile-list');
      hint.append(orbit.node('p', 'note', 'macOS blocked reading this browser\'s data. Grant Full Disk Access to Orbit Browser in System Settings, then click Rescan.'));
      wrap.append(hint);
      return wrap;
    }
    head.append(orbit.node('span', 'import-browser-meta', importPlural(group.profiles.length, 'profile', 'profiles')));
    wrap.append(head);

    const list = orbit.node('div', 'import-profile-list');
    for (const source of group.profiles) {
      const row = orbit.node('label', 'import-profile-row');
      const box = orbit.node('input');
      box.type = 'checkbox';
      box.checked = importSelected.has(source.id);
      box.disabled = importRunning;
      box.onchange = () => {
        if (box.checked) importSelected.add(source.id);
        else importSelected.delete(source.id);
        updateImportButton();
      };
      row.append(
        box,
        orbit.node('span', 'import-profile-title', source.profile),
        orbit.node('span', 'import-profile-desc', describeSource(source)),
      );
      list.append(row);
    }
    wrap.append(list);
    return wrap;
  });

  container.replaceChildren(...nodes);
  const moreRow = element('import-more-row');
  if (extra.length > 0 && primary.length > 0) {
    moreRow.hidden = false;
    element('import-more-toggle').textContent = importShowMore
      ? 'Show fewer browsers'
      : `Show ${extra.length} more ${extra.length === 1 ? 'browser' : 'browsers'} (${extra.map((g) => g.name).join(', ')})`;
  } else {
    moreRow.hidden = true;
  }
  updateImportButton();
};

const renderImportSteps = (steps) => {
  const icons = { done: '✓', running: '◌', warning: '⚠', error: '✕', pending: '·' };
  element('import-steps').replaceChildren(...steps.map((step) => {
    const row = orbit.node('div', 'import-step-row');
    row.dataset.state = step.state || 'pending';
    row.append(
      orbit.node('span', 'import-step-mark', icons[step.state] ?? '·'),
      orbit.node('span', 'import-step-label', step.label),
      orbit.node('span', 'import-step-detail', step.detail ?? ''),
    );
    return row;
  }));
};

const handleImportMessage = (state) => {
  if (state.sources) {
    importSources = state.sources;
    const valid = new Set(importSources.map((s) => s.id));
    importSelected = new Set([...importSelected].filter((id) => valid.has(id)));
    renderImportSources();
    return;
  }
  if (state.customSources) {
    if (state.customDir && !importCustomDirs.includes(state.customDir)) {
      importCustomDirs.push(state.customDir);
    }
    const existing = new Set(importSources.map((s) => s.id));
    for (const s of state.customSources) {
      if (!existing.has(s.id)) {
        importSources.push(s);
        importSelected.add(s.id);
      }
    }
    renderImportSources();
    return;
  }
  const card = element('import-progress-card');
  card.hidden = false;
  if (state.running) {
    importRunning = true;
    element('import-error').hidden = true;
    element('import-summary').hidden = true;
    element('import-warnings').hidden = true;
    element('import-done-actions').hidden = true;
    if (Array.isArray(state.steps)) renderImportSteps(state.steps);
    renderImportSources();
    return;
  }
  importRunning = false;
  renderImportSources();
  if (state.error) {
    const err = element('import-error');
    err.hidden = false;
    err.textContent = `Import failed: ${state.error}`;
    return;
  }
  if (state.done) {
    const d = state.done;
    const parts = [];
    if (d.cookies) parts.push(importPlural(d.cookies, 'cookie', 'cookies'));
    if (d.spaces) parts.push(importPlural(d.spaces, 'space', 'spaces'));
    if (d.bookmarks) parts.push(importPlural(d.bookmarks, 'bookmark', 'bookmarks'));
    if (d.history) parts.push(importPlural(d.history, 'history visit', 'history visits'));
    if (d.extensions) parts.push(importPlural(d.extensions, 'extension', 'extensions'));
    const summary = element('import-summary');
    summary.hidden = false;
    summary.textContent = parts.length
      ? `Imported ${parts.join(', ')}.`
      : 'Nothing new was imported.';
    const warnings = d.warnings ?? [];
    element('import-warnings').hidden = warnings.length === 0;
    element('import-warnings').replaceChildren(...warnings.map((w) => orbit.node('li', '', w)));
    importCreatedSpaceId = d.createdSpaceId ?? null;
    element('import-done-actions').hidden = !importCreatedSpaceId;
    element('import-open-space').hidden = !importCreatedSpaceId;
  }
};

const handleSafariMessage = (state) => {
  const statusEl = element('import-safari-status');
  const btn = element('import-safari-choose');
  btn.disabled = Boolean(state.running);
  if (state.running) {
    statusEl.textContent = state.step ?? 'Importing Safari export…';
    return;
  }
  if (state.error) {
    statusEl.textContent = `Failed: ${state.error}`;
    return;
  }
  if (state.done) {
    const parts = [];
    if (state.done.bookmarks) parts.push(importPlural(state.done.bookmarks, 'bookmark', 'bookmarks'));
    if (state.done.history) parts.push(importPlural(state.done.history, 'history visit', 'history visits'));
    statusEl.textContent = parts.length ? `Imported ${parts.join(', ')}.` : 'Nothing new in that file.';
    const warnings = state.done.warnings ?? [];
    element('import-safari-warnings').hidden = warnings.length === 0;
    element('import-safari-warnings').replaceChildren(...warnings.map((w) => orbit.node('li', '', w)));
  }
};

const scanImportSources = () => {
  importScanned = true;
  element('import-scanning').hidden = false;
  orbit.send('import-scan');
};

element('import-rescan').onclick = () => scanImportSources();
element('import-pick-folder').onclick = () => orbit.send('import-pick-folder');
element('import-more-toggle').onclick = () => {
  importShowMore = !importShowMore;
  renderImportSources();
};
element('import-safari-choose').onclick = () => orbit.send('import-safari');
element('import-open-passwords').onclick = () => orbit.send('passwords');
element('import-open-space').onclick = () => {
  if (importCreatedSpaceId) orbit.send('import-open-space', { spaceId: importCreatedSpaceId });
};
for (const key of ['cookies', 'bookmarks', 'history', 'extensions']) {
  element(`import-opt-${key}`).onchange = updateImportButton;
}
element('import-run-btn').onclick = () => {
  if (importRunning || importSelected.size === 0) return;
  importRunning = true;
  updateImportButton();
  orbit.send('import-run', {
    sources: [...importSelected],
    customDirs: importCustomDirs,
    cookies: element('import-opt-cookies').checked,
    bookmarks: element('import-opt-bookmarks').checked,
    history: element('import-opt-history').checked,
    extensions: element('import-opt-extensions').checked,
    placement: element('import-placement').value,
  });
};

// The tabs across the top: one pane shows at a time, and the address keeps
// which, so a reload comes back to it. A tab that is hidden, such as Agents
// while agents are off, can't be the one.
const tabs = [...document.querySelectorAll('.tabs [data-tab]')];
const shownTabs = () => tabs.filter((tab) => !tab.hidden);
// The tab the address asked for, while it is still hidden: the settings
// that show it are on their way.
let wantedTab = location.hash.slice(1);
const showTab = (name, remember = true) => {
  const tab = shownTabs().find((each) => each.dataset.tab === name) ?? tabs[0];
  for (const each of tabs) {
    const chosen = each === tab;
    each.setAttribute('aria-selected', String(chosen));
    each.tabIndex = chosen ? 0 : -1;
    element(`pane-${each.dataset.tab}`).hidden = !chosen;
  }
  document.querySelector('.panes').scrollTop = 0;
  if (remember) history.replaceState(null, '', `#${tab.dataset.tab}`);
  if (tab.dataset.tab === 'import' && !importScanned) scanImportSources();
};
// Shows or hides a tab's button. The Agents tab, hidden while it is showing,
// gives way to Experimental, where its switch is. The address's tab is
// shown once, when the first settings come.
function showTabButton(name, shown) {
  const tab = element(`tab-${name}`);
  const wasShown = !tab.hidden;
  tab.hidden = !shown;
  if (shown && wantedTab === name) {
    showTab(name, false);
  } else if (!shown && wasShown && tab.getAttribute('aria-selected') === 'true') {
    showTab('experimental');
  }
  wantedTab = null;
}
tabs.forEach((tab) => {
  tab.onclick = () => {
    wantedTab = null;
    showTab(tab.dataset.tab);
  };
  tab.onkeydown = (event) => {
    const step = { ArrowRight: 1, ArrowLeft: -1 }[event.key];
    if (!step) return;
    const shown = shownTabs();
    const next = shown[(shown.indexOf(tab) + step + shown.length) % shown.length];
    wantedTab = null;
    showTab(next.dataset.tab);
    next.focus();
  };
});
showTab(wantedTab, false);

orbit.send('load');
