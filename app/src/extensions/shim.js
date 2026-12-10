// Runs first in every page and the service worker of an installed extension.
//
// Orbit's tabs are Chromium's real pages, so most of the extension APIs work on
// them untouched. What Chromium cannot do is list them, or find "the current
// window": those go through its tab strip, and Orbit has none. This fills that
// gap with the browser's own state, reached through the extension's hidden
// host page (see host.js).
(() => {
  const chrome = globalThis.chrome;
  if (globalThis.__orbitBridge || !chrome?.runtime?.getManifest) return;
  globalThis.__orbitBridge = true;

  // Taken now: hardened extensions (MetaMask's LavaMoat) take globals away
  // once they start.
  const setInterval = globalThis.setInterval.bind(globalThis);
  const clearInterval = globalThis.clearInterval.bind(globalThis);
  const setTimeout = globalThis.setTimeout.bind(globalThis);
  const clearTimeout = globalThis.clearTimeout.bind(globalThis);
  const location = globalThis.location;
  const Set = globalThis.Set;

  const define = (object, name, value) => {
    try {
      Object.defineProperty(object, name, { value, configurable: true, writable: true });
    } catch {
      object[name] = value;
    }
  };

  // Chromium forgets extensions loaded at launch, so it tells each one it was
  // just installed every time Orbit starts, and many then open their welcome
  // page again. The version that was here last launch is kept in the
  // extension's own cache storage: a reinstall of it is Chrome's silence, and
  // of another version an update.
  const installed = chrome.runtime.onInstalled;
  if (typeof installed?.addListener === 'function' && globalThis.caches) {
    const version = chrome.runtime.getManifest().version;
    const MARK = 'https://orbit.invalid/installed-version';
    // What the cache and the mark were called while the browser was Bark:
    // read once, so an extension from then is not told it is new.
    const OLD_CACHE = 'bark';
    const OLD_MARK = 'https://bark.invalid/installed-version';
    const before = caches
      .open('orbit')
      .then(async (cache) => {
        const had =
          (await cache.match(MARK)) ??
          (await caches.match(OLD_MARK, { cacheName: OLD_CACHE }).catch(() => undefined));
        const known = had ? await had.text() : null;
        await cache.put(MARK, new Response(version));
        // Only once the new mark is there: the worker and a page may both be
        // at this for the first time.
        caches.delete(OLD_CACHE).catch(() => {});
        return known;
      })
      .catch(() => null);
    const relays = new WeakMap();
    const relayFor = (listener) => {
      if (typeof listener !== 'function') return listener;
      if (!relays.has(listener)) {
        relays.set(listener, (details) => {
          if (details?.reason !== 'install') return listener(details);
          before.then((known) => {
            if (known === null) listener(details);
            else if (known !== version) listener({ ...details, reason: 'update', previousVersion: known });
          });
        });
      }
      return relays.get(listener);
    };
    for (const name of ['addListener', 'removeListener', 'hasListener']) {
      const original = installed[name].bind(installed);
      define(installed, name, (listener) => original(relayFor(listener)));
    }
  }

  // Talking to the browser. Calls are repeated until the host page has them:
  // at startup the service worker can run before the page is up.
  const channel = new BroadcastChannel('orbit-bridge');
  const prefix = crypto.randomUUID();
  const pending = new Map();
  let nextCall = 0;
  const events = new Map();

  channel.onmessage = ({ data }) => {
    if (data.kind === 'hello') {
      for (const name of events.keys()) channel.postMessage({ kind: 'listen', name });
      // `host.html` just loaded or reloaded with a fresh `seen` map; retry
      // non-held, non-patient (or not-yet-acked) in-flight calls immediately so
      // previously-`ack`ed calls that lost their reply during reload do not hang
      // until timeout, without duplicating already-held or patient user flows.
      for (const entry of pending.values()) {
        if (entry.held || (entry.patient && entry.acked)) continue;
        clearInterval(entry.resend);
        entry.resend = setInterval(() => channel.postMessage(entry.message), 200);
        channel.postMessage(entry.message);
      }
      return;
    }
    const call = pending.get(data.id);
    if (!call) return;
    if (data.kind === 'ack') {
      call.acked = true;
      clearInterval(call.resend);
    } else if (data.kind === 'hold') {
      // Kept for after a first run, which can take the user a while, though
      // not for ever: awake meanwhile, as a patient call is. Held, it has
      // arrived, so no more sending it either.
      call.held = true;
      call.acked = true;
      clearInterval(call.resend);
      clearTimeout(call.timeout);
      call.timeout = setTimeout(call.expire, HELD);
      call.awake ??= setInterval(() => chrome.runtime.getPlatformInfo(() => {}), 20000);
    } else if (data.kind === 'reply') {
      pending.delete(data.id);
      clearInterval(call.resend);
      clearTimeout(call.timeout);
      clearInterval(call.awake);
      data.error ? call.reject(new Error(data.error)) : call.resolve(data.value);
    }
  };

  // A patient call waits on the user, who may take a while, and whose answer
  // would otherwise find the service worker asleep.
  const call = (method, args, { patient = false, limit = 30000 } = {}) =>
    new Promise((resolve, reject) => {
      const id = `${prefix}:${++nextCall}`;
      const message = { kind: 'call', id, method, args };
      const entry = { resolve, reject, message, patient, held: false, acked: false };
      entry.resend = setInterval(() => channel.postMessage(message), 200);
      entry.expire = () => {
        pending.delete(id);
        clearInterval(entry.resend);
        clearInterval(entry.awake);
        reject(new Error(`The browser did not answer ${method}`));
      };
      entry.timeout = patient ? null : setTimeout(entry.expire, limit);
      entry.awake = patient
        ? setInterval(() => chrome.runtime.getPlatformInfo(() => {}), 20000)
        : null;
      pending.set(id, entry);
      channel.postMessage(message);
    });

  // How long a call the browser holds may wait: see `kind: 'hold'`.
  const HELD = 30 * 60000;
  // What the browser says to something a first run has no room for.
  const NOT_YET = "The browser isn't open yet";
  // Whether a tab may be reloaded, taken back or forward, or unloaded: not a
  // first run's welcome page. Quick, and if the browser cannot say, as when
  // this extension's host page is down, it goes ahead as it always has.
  const mayChange = (id) =>
    call('tabs.mayChange', [id], { limit: 2000 }).catch((error) => {
      if (error.message === NOT_YET) throw error;
    });

  const failWith = (callback) => (error) => {
    const prev = Object.getOwnPropertyDescriptor(chrome.runtime, 'lastError');
    define(chrome.runtime, 'lastError', { message: error.message });
    try {
      callback();
    } finally {
      if (prev === undefined) {
        delete chrome.runtime.lastError;
      } else {
        try {
          Object.defineProperty(chrome.runtime, 'lastError', prev);
        } catch {}
      }
    }
  };

  // Extensions call these with a callback or for a promise.
  const api = (object, name, run) => {
    if (!object) return;
    define(object, name, (...args) => {
      const callback = typeof args.at(-1) === 'function' ? args.pop() : null;
      const result = Promise.resolve().then(() => run(...args));
      if (!callback) return result;
      result.then(callback, failWith(callback));
    });
  };

  class OrbitEvent {
    listeners = new Set();
    constructor(name) {
      this.name = name;
    }
    addListener(listener) {
      this.listeners.add(listener);
      channel.postMessage({ kind: 'listen', name: this.name });
    }
    removeListener(listener) {
      this.listeners.delete(listener);
    }
    hasListener(listener) {
      return this.listeners.has(listener);
    }
    hasListeners() {
      return this.listeners.size > 0;
    }
  }

  const event = (object, property, name) => {
    if (!object) return;
    const orbitEvent = new OrbitEvent(name);
    events.set(name, orbitEvent);
    define(object, property, orbitEvent);
  };
  const pass = (object, ns, specs) => {
    for (const [name, defaults] of specs) {
      api(object, name, (...args) =>
        call(`${ns}.${name}`, args.length ? args : (defaults ?? [])),
      );
    }
  };
  const bindEvents = (object, ns, names) => {
    for (const name of names) event(object, name, `${ns}.${name}`);
  };

  // Events arrive as runtime messages, because those wake a sleeping service
  // worker. The extension's own listeners must not see them. Its content
  // scripts can send it messages too, and wallets pass on what pages post, so
  // an event counts only if it comes from the host page.
  const hostPage = chrome.runtime.getURL('orbit_bridge/host.html');
  const isEvent = (message, sender) => message?.__orbit === 'event' && sender?.url === hostPage;
  const onMessage = chrome.runtime.onMessage;
  onMessage.addListener((message, sender) => {
    if (!isEvent(message, sender)) return;
    for (const listener of [...(events.get(message.name)?.listeners ?? [])]) {
      try {
        listener(...message.args);
      } catch (error) {
        console.error(error);
      }
    }
  });
  const filtered = new WeakMap();
  const userMessageListeners = new Set();
  const filter = (listener) => {
    if (!filtered.has(listener)) {
      filtered.set(listener, (message, sender, respond) =>
        isEvent(message, sender) ? undefined : listener(message, sender, respond),
      );
    }
    return filtered.get(listener);
  };
  define(chrome.runtime, 'onMessage', {
    addListener: (listener) => {
      if (typeof listener !== 'function') return onMessage.addListener(listener);
      const wrapped = filter(listener);
      onMessage.addListener(wrapped);
      if (onMessage.hasListener(wrapped)) userMessageListeners.add(listener);
    },
    removeListener: (listener) => {
      if (typeof listener !== 'function') return onMessage.removeListener(listener);
      userMessageListeners.delete(listener);
      onMessage.removeListener(filter(listener));
    },
    hasListener: (listener) =>
      typeof listener === 'function' && onMessage.hasListener(filter(listener)),
    hasListeners: () => userMessageListeners.size > 0,
  });

  const manifest = chrome.runtime.getManifest();

  // Tabs carry their address only for extensions allowed to see it: the
  // browser takes it out before they get here.
  const state = () => call('state', []);

  const matches = (pattern, url) => {
    if (pattern === '<all_urls>') return /^(https?|file|ftp):/.test(url);
    const parts = /^(\*|[^:]+):\/\/([^/]*)(\/.*)$/.exec(pattern);
    if (!parts) return false;
    const glob = (text) => text.replace(/[.+?^${}()|[\]\\]/g, '\\$&').replace(/\*/g, '.*');
    const scheme = parts[1] === '*' ? 'https?' : glob(parts[1]);
    const host =
      parts[2] === '*'
        ? '[^/]*'
        : parts[2].startsWith('*.')
          ? `([^/]*\\.)?${glob(parts[2].slice(2))}`
          : glob(parts[2]);
    return new RegExp(`^${scheme}://${host}${glob(parts[3])}$`).test(url);
  };

  const isCurrent = (windowId) =>
    windowId === chrome.windows?.WINDOW_ID_CURRENT || windowId === -2;

  const query = (info, { tabs, windows, focused }) =>
    tabs.filter((tab) => {
      const urls = info.url === undefined ? null : [info.url].flat();
      const titled = (title) =>
        new RegExp(`^${title.split('*').map((part) => part.replace(/[.+?^${}()|[\]\\]/g, '\\$&')).join('.*')}$`, 'i');
      return (
        (info.active === undefined || tab.active === info.active) &&
        (info.pinned === undefined || tab.pinned === info.pinned) &&
        (info.audible === undefined || tab.audible === info.audible) &&
        (info.muted === undefined || tab.mutedInfo.muted === info.muted) &&
        (info.status === undefined || tab.status === info.status) &&
        (info.index === undefined || tab.index === info.index) &&
        (info.currentWindow === undefined || (tab.windowId === focused) === info.currentWindow) &&
        (info.lastFocusedWindow === undefined ||
          (tab.windowId === focused) === info.lastFocusedWindow) &&
        (info.windowId === undefined ||
          tab.windowId === (isCurrent(info.windowId) ? focused : info.windowId)) &&
        (info.windowType === undefined ||
          windows.find((window) => window.id === tab.windowId)?.type === info.windowType) &&
        (info.title === undefined ||
          (typeof tab.title === 'string' && titled(info.title).test(tab.title))) &&
        (!urls || (typeof tab.url === 'string' && urls.some((pattern) => matches(pattern, tab.url))))
      );
    });

  const activeId = async () => {
    const current = await state();
    const tab = query({ active: true, currentWindow: true }, current)[0];
    if (!tab) throw new Error('No active tab');
    return tab.id;
  };

  const { tabs, windows, action, sidePanel, identity, contextMenus, commands, permissions } = chrome;

  // The tab this page is in, if it is in one the browser lists. A popup, a
  // side panel and the service worker are not.
  const nativeGetCurrent = tabs?.getCurrent?.bind(tabs);
  const ownTab = async (current) => {
    const tab = await nativeGetCurrent?.();
    return current.tabs.find((known) => known.id === tab?.id);
  };

  if (tabs) {
    api(tabs, 'query', async (info = {}) => query(info, await state()));
    api(tabs, 'get', async (id) => {
      const tab = (await state()).tabs.find((tab) => tab.id === id);
      if (!tab) throw new Error(`No tab with id: ${id}.`);
      return tab;
    });
    api(tabs, 'getCurrent', async () => ownTab(await state()));
    pass(tabs, 'tabs', [['create', [{}]]]);
    api(tabs, 'duplicate', async (id) => {
      const tab = (await state()).tabs.find((tab) => tab.id === id);
      if (!tab) throw new Error(`No tab with id: ${id}.`);
      return call('tabs.create', [{ url: tab.url }]);
    });
    api(tabs, 'remove', (ids) => call('tabs.remove', [[ids].flat()]));
    api(tabs, 'update', async (...args) => {
      const properties = args.pop() ?? {};
      const id = args[0] ?? (await activeId());
      return call('tabs.update', [id, properties]);
    });
    api(tabs, 'captureVisibleTab', (...args) => {
      const windowId = typeof args[0] === 'number' ? args[0] : null;
      const options = args.find((arg) => arg && typeof arg === 'object') ?? {};
      return call('tabs.captureVisibleTab', [windowId, options]);
    });
    const nativeReload = tabs.reload.bind(tabs);
    api(tabs, 'reload', async (...args) => {
      const given = typeof args[0] === 'number' || args[0] == null ? args.shift() : null;
      const id = given ?? (await activeId().catch(() => null));
      // No tab Orbit knows showing, as with a popup in front: Chromium's
      // own, which no first run has.
      if (id == null) return nativeReload(...args);
      // Asked first: a first run's welcome page reloaded would start over.
      await mayChange(id);
      return nativeReload(id, ...args);
    });
    // As are the ways back, forward and out of memory, which would leave
    // that page for the blank one before it, or none.
    for (const name of ['goBack', 'goForward', 'discard']) {
      if (typeof tabs[name] !== 'function') continue;
      const native = tabs[name].bind(tabs);
      api(tabs, name, async (...args) => {
        const given = typeof args[0] === 'number' || args[0] == null ? args.shift() : null;
        // Discard with no tab is Chromium's to choose, the least needed,
        // which is never the tab showing: so never a first run's welcome
        // page, whatever is behind it.
        if (given == null && name === 'discard') return native(...args);
        const id = given ?? (await activeId().catch(() => null));
        if (id == null) return native(...args);
        await mayChange(id);
        return native(id, ...args);
      });
    }
    bindEvents(tabs, 'tabs', ['onActivated', 'onCreated', 'onRemoved', 'onUpdated']);
  }

  // Orbit's own extension, whose id its key fixes: it is the browser's
  // pages, the welcome page among them, so no other extension turns it off.
  const ORBIT = 'eaeakgfkglejjkogeeofpjipolgpfmgo';
  const { management } = chrome;
  if (management) {
    for (const name of ['setEnabled', 'uninstall']) {
      if (typeof management[name] !== 'function') continue;
      const native = management[name].bind(management);
      api(management, name, async (id, ...args) => {
        if (id === ORBIT) throw new Error("Orbit's own extension can't be changed");
        return native(id, ...args);
      });
    }
  }

  if (windows) {
    const withTabs = (window, tabs, options) =>
      options?.populate
        ? { ...window, tabs: tabs.filter((tab) => tab.windowId === window.id) }
        : window;
    const windowOf = async (pick, options) => {
      const current = await state();
      const id = await pick(current);
      const window = current.windows.find((window) => window.id === id);
      if (!window) throw new Error('No window');
      return withTabs(window, current.tabs, options);
    };
    // A wallet's confirmation window asks this to learn that it is a popup,
    // and may no longer have the focus.
    api(windows, 'getCurrent', (options) =>
      windowOf(async (current) => (await ownTab(current))?.windowId ?? current.focused, options),
    );
    api(windows, 'getLastFocused', (options) => windowOf(({ focused }) => focused, options));
    api(windows, 'get', (id, options) =>
      windowOf(({ focused }) => (isCurrent(id) ? focused : id), options),
    );
    api(windows, 'getAll', async (options) => {
      const current = await state();
      return current.windows.map((window) => withTabs(window, current.tabs, options));
    });
    pass(windows, 'windows', [['create', [{}]], ['update', [undefined, {}]], ['remove']]);
    bindEvents(windows, 'windows', ['onFocusChanged', 'onCreated', 'onRemoved']);
  }

  if (action) {
    const pickSized = (value, match) => {
      if (match(value)) return value;
      if (!value || typeof value !== 'object') return null;
      for (const size of ['32', '48', '64', '16']) {
        if (match(value[size])) return value[size];
      }
      return Object.values(value).find(match) ?? null;
    };
    const isImageData = (value) =>
      Boolean(value && typeof value.width === 'number' && typeof value.height === 'number' && value.data);
    const encodeImageData = async (raw) => {
      const imageData = pickSized(raw, isImageData);
      if (!imageData) return null;
      try {
        if (typeof OffscreenCanvas !== 'undefined') {
          const canvas = new OffscreenCanvas(imageData.width, imageData.height);
          const ctx = canvas.getContext('2d');
          if (!ctx) return null;
          ctx.putImageData(imageData, 0, 0);
          const blob = await canvas.convertToBlob({ type: 'image/png' });
          const bytes = new Uint8Array(await blob.arrayBuffer());
          let bin = '';
          for (let i = 0; i < bytes.length; i += 0x8000) {
            bin += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
          }
          return `data:image/png;base64,${btoa(bin)}`;
        }
        if (typeof document !== 'undefined') {
          const canvas = document.createElement('canvas');
          canvas.width = imageData.width;
          canvas.height = imageData.height;
          const ctx = canvas.getContext('2d');
          if (!ctx) return null;
          ctx.putImageData(imageData, 0, 0);
          return canvas.toDataURL('image/png');
        }
      } catch {
        return null;
      }
      return null;
    };

    // Chromium keeps these, but only shows them in a toolbar Orbit does not
    // have, so the browser is told as well.
    for (const name of ['setBadgeText', 'setBadgeBackgroundColor', 'setPopup', 'setTitle']) {
      const native = action[name].bind(action);
      api(action, name, async (details) => {
        await native(details);
        await call('action.set', [name, details]);
      });
    }
    const nativeSetIcon = action.setIcon?.bind(action);
    api(action, 'setIcon', async (details = {}) => {
      await nativeSetIcon?.(details);
      const path = pickSized(details?.path, (value) => typeof value === 'string');
      const dataUrl = path ? null : await encodeImageData(details?.imageData);
      await call('action.set', ['setIcon', { path, dataUrl, tabId: details?.tabId }]);
    });
    api(action, 'getUserSettings', async () => ({ isOnToolbar: true }));
    api(action, 'openPopup', () => call('action.openPopup', []));
    event(action, 'onClicked', 'action.onClicked');
  }

  if (permissions) {
    const requiredPerms = new Set(manifest.permissions ?? []);
    const optionalPerms = new Set(manifest.optional_permissions ?? []);
    const requiredOrigins = new Set([
      ...(manifest.host_permissions ?? []),
      ...(manifest.content_scripts ?? []).flatMap((script) => script.matches ?? []),
    ]);
    const optionalOrigins = new Set(manifest.optional_host_permissions ?? []);
    const grantedPerms = new Set(requiredPerms);
    const grantedOrigins = new Set(requiredOrigins);
    const originCovered = (origin, allowed) => {
      if (allowed.has(origin) || allowed.has('<all_urls>') || allowed.has('*://*/*')) return true;
      for (const pattern of allowed) {
        if (matches(pattern, origin)) return true;
      }
      return false;
    };
    const nativeContains = permissions.contains?.bind(permissions);
    const nativeGetAll = permissions.getAll?.bind(permissions);
    const nativeRequest = permissions.request?.bind(permissions);
    const nativeRemove = permissions.remove?.bind(permissions);

    api(permissions, 'contains', async (perms = {}) => {
      if (nativeContains) {
        const native = await nativeContains(perms).catch(() => null);
        if (native === true) return true;
      }
      const wantedPerms = perms.permissions ?? [];
      const wantedOrigins = perms.origins ?? [];
      return (
        wantedPerms.every((perm) => grantedPerms.has(perm)) &&
        wantedOrigins.every((origin) => originCovered(origin, grantedOrigins))
      );
    });

    api(permissions, 'getAll', async () => {
      const native = nativeGetAll ? await nativeGetAll().catch(() => null) : null;
      return {
        permissions: [...new Set([...(native?.permissions ?? []), ...grantedPerms])],
        origins: [...new Set([...(native?.origins ?? []), ...grantedOrigins])],
      };
    });

    api(permissions, 'request', async (perms = {}) => {
      const wantedPerms = perms.permissions ?? [];
      const wantedOrigins = perms.origins ?? [];
      const declared =
        wantedPerms.every((perm) => requiredPerms.has(perm) || optionalPerms.has(perm)) &&
        wantedOrigins.every(
          (origin) => originCovered(origin, requiredOrigins) || originCovered(origin, optionalOrigins),
        );
      if (!declared) {
        throw new Error('Only permissions specified in the manifest may be requested');
      }
      if (nativeRequest) {
        const granted = await nativeRequest(perms).catch(() => true);
        if (granted === false) return false;
      }
      for (const perm of wantedPerms) grantedPerms.add(perm);
      for (const origin of wantedOrigins) grantedOrigins.add(origin);
      return true;
    });

    api(permissions, 'remove', async (perms = {}) => {
      const wantedPerms = perms.permissions ?? [];
      const wantedOrigins = perms.origins ?? [];
      if (wantedPerms.some((perm) => requiredPerms.has(perm))) {
        throw new Error('Cannot remove required permissions');
      }
      if (nativeRemove) {
        await nativeRemove(perms).catch(() => false);
      }
      for (const perm of wantedPerms) grantedPerms.delete(perm);
      for (const origin of wantedOrigins) grantedOrigins.delete(origin);
      return true;
    });
  }

  if (sidePanel) {
    pass(sidePanel, 'sidePanel', [['open', [{}]], ['close', [{}]]]);
    // Chromium holds these too and gives them back, but never acts on them.
    for (const name of ['setOptions', 'setPanelBehavior']) {
      const native = sidePanel[name]?.bind(sidePanel);
      api(sidePanel, name, async (options = {}) => {
        const synced = call(`sidePanel.${name}`, [options]);
        await native?.(options);
        await synced;
      });
    }
    bindEvents(sidePanel, 'sidePanel', ['onOpened', 'onClosed']);
  }

  if (contextMenus) {
    const clicks = new Map();
    let nextItem = 0;
    let hearing = false;
    const ensureHearing = () => {
      if (!hearing) {
        hearing = true;
        contextMenus.onClicked.addListener((info, tab) =>
          clicks.get(info.menuItemId)?.(info, tab),
        );
      }
    };
    // Returns its id right away, as Chromium's does, before the browser knows.
    define(contextMenus, 'create', (properties, done) => {
      const { onclick, ...item } = properties ?? {};
      item.id ??= `${prefix}:${++nextItem}`;
      if (typeof onclick === 'function') {
        clicks.set(item.id, onclick);
        ensureHearing();
      } else {
        clicks.delete(item.id);
      }
      const result = call('contextMenus.create', [item]);
      result.then(
        () => done?.(),
        (error) => {
          if (clicks.get(item.id) === onclick) clicks.delete(item.id);
          if (done) failWith(done)(error);
        },
      );
      return item.id;
    });
    api(contextMenus, 'update', async (id, properties = {}) => {
      const { onclick, ...changes } = properties ?? {};
      await call('contextMenus.update', [id, changes]);
      if (Object.prototype.hasOwnProperty.call(properties ?? {}, 'onclick')) {
        if (typeof onclick === 'function') {
          clicks.set(id, onclick);
          ensureHearing();
        } else {
          clicks.delete(id);
        }
      }
    });
    api(contextMenus, 'remove', async (id) => {
      await call('contextMenus.remove', [id]);
      clicks.delete(id);
    });
    api(contextMenus, 'removeAll', async () => {
      await call('contextMenus.removeAll', []);
      clicks.clear();
    });
    event(contextMenus, 'onClicked', 'contextMenus.onClicked');
  }

  if (commands) event(commands, 'onCommand', 'commands.onCommand');

  if (identity) {
    const patient = { patient: true };
    api(identity, 'launchWebAuthFlow', (details = {}) =>
      call('identity.launchWebAuthFlow', [details], patient),
    );
    // Promises get an object, and callbacks the two values apart.
    define(identity, 'getAuthToken', (...args) => {
      const callback = typeof args.at(-1) === 'function' ? args.pop() : null;
      const result = call('identity.getAuthToken', [args[0] ?? {}], patient);
      if (!callback) return result;
      result.then(({ token, grantedScopes }) => callback(token, grantedScopes), failWith(callback));
    });
    pass(identity, 'identity', [['removeCachedAuthToken', [{}]], ['clearAllCachedAuthTokens']]);
    // Orbit has no signed-in browser profile to say anything about.
    api(identity, 'getProfileUserInfo', async () => ({ email: '', id: '' }));
    api(identity, 'getAccounts', async () => []);
    define(identity, 'getRedirectURL', (path = '') =>
      `https://${chrome.runtime.id}.chromiumapp.org/${`${path}`.replace(/^\//, '')}`,
    );
  }

  const nativeContexts = chrome.runtime.getContexts?.bind(chrome.runtime);
  if (nativeContexts) {
    // Chromium takes a popup or panel here for an ordinary tab.
    api(chrome.runtime, 'getContexts', async (filter = {}) => {
      const known = await call('runtime.contexts', []);
      const pages = new Set(known.map((context) => context.documentUrl));
      const wanted = (context) =>
        !filter.contextTypes || filter.contextTypes.includes(context.contextType);
      const native = await nativeContexts(filter);
      return [...native.filter((context) => !pages.has(context.documentUrl)), ...known.filter(wanted)];
    });
  }

  api(chrome.runtime, 'openOptionsPage', async () => {
    const page = manifest.options_ui?.page ?? manifest.options_page;
    if (page) await call('tabs.create', [{ url: chrome.runtime.getURL(page) }]);
  });

  if (typeof window !== 'undefined') {
    // Chromium would close the browser behind the app's back. A popup that
    // closes itself after a click, a side panel, and a page in a tab or window
    // all go through here.
    window.close = () => {
      const href = location.href;
      const closing = chrome.tabs?.getCurrent ? chrome.tabs.getCurrent() : Promise.resolve();
      closing.catch(() => {}).then((tab) => call('page.close', [tab?.id ?? null, href]));
    };
  }
})();
