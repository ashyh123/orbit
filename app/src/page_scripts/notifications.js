// Stands in for the web's Notification API, which Alloy-style pages lack.
// Delivery and the permission itself live in the app: what is said here about
// either is only a page's own view, and the app checks both again.
(() => {
  try {
    const STORED = 'orbit:notification-permission';
    const MAX_SHOWN = 100;

    // A frame of the page's own origin shares the page's notifications, and a
    // frame of another origin gets none, as in Chrome: replies from the app
    // only reach the main frame.
    const inTop = window === window.top;
    let parentApi = null;
    if (!inTop) {
      try {
        parentApi = window.top.Notification ? window.top : null;
      } catch {}
    }
    if (parentApi) {
      window.Notification = parentApi.Notification;
      const own = window.ServiceWorkerRegistration?.prototype;
      const shared = parentApi.ServiceWorkerRegistration?.prototype;
      if (own && shared) {
        own.showNotification = shared.showNotification;
        own.getNotifications = shared.getNotifications;
      }
      return;
    }

    // Pages read `permission` as they load, before any reply can arrive, so
    // the last answer is kept in the page's own storage for the next load.
    let permission = 'default';
    if (!inTop) {
      permission = 'denied';
    } else {
      try {
        // Under the name it had while the browser was Bark, until it is set again.
        const stored =
          localStorage.getItem(STORED) ?? localStorage.getItem('bark:notification-permission');
        if (stored === 'granted' || stored === 'denied') permission = stored;
      } catch {}
    }

    let opened;
    const ready = new Promise(resolve => {
      opened = resolve;
      if (!inTop) resolve();
    });
    const bridge = window[Symbol.for('gpui.bridge')](
      'gpui-cef:message:orbit-notify:',
      'gpui.bridge.n',
      reply => {
        if (typeof reply.permission === 'string') {
          setPermission(reply.permission);
          opened();
        }
        if (reply.event) receive(String(reply.id), reply.event);
      },
    );
    const send = bridge.send;
    const waiting = [];
    const shown = new Map();
    const fromWorker = new WeakSet();
    let nextId = 0;
    const idPrefix = 'n' + Math.random().toString(36).slice(2, 10) + '-';

    const setPermission = value => {
      permission = value;
      try {
        localStorage.removeItem('bark:notification-permission');
        if (value === 'default') localStorage.removeItem(STORED);
        else localStorage.setItem(STORED, value);
      } catch {}
      if (value !== 'default') for (const resolve of waiting.splice(0)) resolve(value);
    };

    class Notification extends EventTarget {
      #id = idPrefix + nextId++;
      #options;
      #title;
      #closed = false;
      #handlers = {};

      constructor(title, options = {}) {
        super();
        if (arguments.length === 0) {
          throw new TypeError("Failed to construct 'Notification': 1 argument required.");
        }
        this.#title = String(title);
        this.#options = options === null ? {} : Object(options);
        for (const type of ['click', 'close', 'error', 'show']) {
          this.addEventListener(type, event => {
            const handler = this.#handlers[type];
            if (typeof handler === 'function') handler.call(this, event);
          });
        }
        ready.then(() => this.#present());
      }

      static get permission() {
        return permission;
      }

      static get maxActions() {
        return 0;
      }

      static requestPermission(callback) {
        // After the app's first reply: until then `permission` is only what
        // the last load stored, which may have been forgotten since.
        const answer = new Promise(resolve => {
          ready.then(() => {
            if (permission !== 'default') return resolve(permission);
            waiting.push(resolve);
            send({ kind: 'ask' });
          });
        });
        if (typeof callback === 'function') answer.then(callback);
        return answer;
      }

      #fire(type) {
        this.dispatchEvent(new Event(type, { cancelable: type === 'click' }));
      }

      #present() {
        if (this.#closed) return;
        if (permission !== 'granted') return this.#fire('error');
        if (this.tag) {
          for (const [id, other] of shown) {
            if (other.tag === this.tag) {
              shown.delete(id);
              other.#fire('close');
            }
          }
        }
        shown.set(this.#id, this);
        if (shown.size > MAX_SHOWN) shown.delete(shown.keys().next().value);
        send({
          kind: 'show',
          id: this.#id,
          title: this.title,
          body: this.body,
          tag: this.tag,
          silent: this.silent === true,
        });
      }

      // What the app reports about a notification it was given.
      static receive(id, event) {
        const notification = shown.get(id);
        if (!notification) return;
        if (event === 'shown') return notification.#fire('show');
        shown.delete(id);
        if (event === 'failed') return notification.#fire('error');
        if (event === 'clicked') notification.#fire('click');
        notification.#fire('close');
      }

      close() {
        if (this.#closed) return;
        this.#closed = true;
        if (!shown.delete(this.#id)) return;
        send({ kind: 'close', id: this.#id });
        setTimeout(() => this.#fire('close'));
      }

      get title() { return this.#title; }

      static {
        const def = (p, get, set) =>
          Object.defineProperty(this.prototype, p, { get, set, configurable: true, enumerable: true });
        for (const [k, d] of [
          ['body'],
          ['tag'],
          ['icon'],
          ['badge'],
          ['image'],
          ['dir', 'auto'],
          ['lang'],
        ]) {
          def(k, function () { return String(this.#options[k] ?? d ?? ''); });
        }
        for (const k of ['renotify', 'requireInteraction']) {
          def(k, function () { return Boolean(this.#options[k]); });
        }
        for (const [k, fn] of [
          ['data', o => o.data ?? null],
          ['silent', o => o.silent ?? null],
          ['timestamp', o => Number(o.timestamp ?? Date.now())],
          ['vibrate', o => Array.from(o.vibrate ?? [])],
          ['actions', () => []],
        ]) {
          def(k, function () { return fn(this.#options); });
        }
        for (const t of ['click', 'close', 'error', 'show']) {
          def(
            'on' + t,
            function () { return this.#handlers[t] ?? null; },
            function (v) { this.#handlers[t] = v; },
          );
        }
      }
    }

    const receive = Notification.receive;
    delete Notification.receive;
    Object.defineProperty(window, 'Notification', {
      value: Notification,
      writable: true,
      configurable: true,
    });

    // A service worker is out of reach of page scripts, so only calls made
    // from the page itself land here, and `notificationclick` never fires.
    const registration = window.ServiceWorkerRegistration?.prototype;
    if (registration) {
      registration.showNotification = function showNotification(title, options) {
        if (arguments.length === 0) {
          return Promise.reject(new TypeError('1 argument required.'));
        }
        if (permission !== 'granted') {
          return Promise.reject(
            new TypeError('No notification permission has been granted for this origin.'),
          );
        }
        return new Promise((resolve, reject) => {
          const notification = new Notification(title, options);
          fromWorker.add(notification);
          notification.addEventListener('show', () => resolve());
          notification.addEventListener('error', () => {
            reject(new TypeError('The notification could not be shown.'));
          });
        });
      };
      registration.getNotifications = function getNotifications(filter) {
        const tag = filter?.tag;
        return Promise.resolve(
          [...shown.values()].filter(
            notification =>
              fromWorker.has(notification) && (tag === undefined || notification.tag === tag),
          ),
        );
      };
    }

    if (!inTop) return;

    const permissions = window.Permissions?.prototype;
    const query = permissions?.query;
    if (query) {
      permissions.query = function (descriptor) {
        return Reflect.apply(query, this, [descriptor]).then(status => {
          if (descriptor?.name === 'notifications') {
            Object.defineProperty(status, 'state', {
              get: () => (permission === 'default' ? 'prompt' : permission),
            });
          }
          return status;
        });
      };
    }

    bridge.hello();
  } catch {}
})();
