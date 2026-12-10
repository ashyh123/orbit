// The hidden page Orbit keeps open for each extension: the one place that both
// has the extension's APIs and is reachable from the browser. Extension code
// talks to it over a BroadcastChannel (see shim.js); it talks to the browser
// through console lines, and the browser answers by running __orbit* here.
//
// An extension that opens all its files to the web opens this one too. Framed
// in a site it could do nothing the browser would hear, so it does nothing.
if (window !== window.top) throw new Error('Not the host page');

const channel = new BroadcastChannel('orbit-bridge');
// Under the name it had while the browser was Bark, until it is written again.
const loadListening = () => {
  try {
    const stored =
      localStorage.getItem('orbit.listening') ?? localStorage.getItem('bark.listening');
    if (!stored) return [];
    const parsed = JSON.parse(stored);
    return Array.isArray(parsed) ? parsed.filter((name) => typeof name === 'string') : [];
  } catch {
    return [];
  }
};
const listening = new Set(loadListening());
const toBrowser = (message) => console.debug(`gpui-cef:message:${JSON.stringify(message)}`);
const SEEN_TTL_MS = 35 * 60 * 1000;
const SEEN_MAX = 1024;
const seen = new Map();
const pruneSeen = (now) => {
  for (const [id, at] of seen) {
    if (now - at > SEEN_TTL_MS) {
      seen.delete(id);
    } else {
      break;
    }
  }
  while (seen.size >= SEEN_MAX) {
    const oldest = seen.keys().next().value;
    seen.delete(oldest);
  }
};

channel.onmessage = ({ data }) => {
  if (!data || typeof data !== 'object') return;
  if (data.kind === 'call') {
    channel.postMessage({ kind: 'ack', id: data.id });
    // A repeat of a call that crossed with its ack.
    const now = Date.now();
    const prev = seen.get(data.id);
    if (prev !== undefined && now - prev <= SEEN_TTL_MS) return;
    if (prev !== undefined) seen.delete(data.id);
    pruneSeen(now);
    seen.set(data.id, now);
    toBrowser({ id: data.id, method: data.method, args: data.args });
  } else if (data.kind === 'listen' && !listening.has(data.name)) {
    listening.add(data.name);
    try {
      localStorage.setItem('orbit.listening', JSON.stringify([...listening]));
    } catch {}
  }
};

// A call the browser keeps for later, as a popup asked for during a first
// run: the extension waits longer for it.
window.__orbitHold = (id) => channel.postMessage({ kind: 'hold', id });

window.__orbitReply = (id, value, error) => {
  seen.delete(id);
  channel.postMessage({ kind: 'reply', id, value, error });
};

// Only events something listens for, or every tab change would wake every
// extension's service worker.
window.__orbitEvent = (name, args) => {
  if (listening.has(name)) {
    chrome.runtime.sendMessage({ __orbit: 'event', name, args }).catch(() => {});
  }
};

channel.postMessage({ kind: 'hello' });
