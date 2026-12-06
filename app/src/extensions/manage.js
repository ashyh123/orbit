// The Manage Extensions page. It only shows what the browser sends it and
// says what was pressed: core.js carries both ways.
const channel = new BroadcastChannel('orbit-manage');
const list = document.getElementById('list');
const empty = document.getElementById('empty');
const template = document.getElementById('row');
const update = document.getElementById('update');
const note = document.getElementById('note');
const blocker = document.getElementById('blocker');
const heading = document.querySelector('h1');
const send = (action, key) => channel.postMessage({ action, key });
// How long Remove waits for the second press.
const CONFIRM_WINDOW = 3000;

const row = (extension, meta) => {
  const node = template.content.firstElementChild.cloneNode(true);
  const part = (selector) => node.querySelector(selector);
  node.classList.toggle('off', !extension.enabled);
  if (extension.icon) part('img').src = extension.icon;
  else part('img').hidden = true;
  part('.name').textContent = extension.name;
  part('.version').textContent = extension.version;
  part('.description').textContent = extension.description;
  part('.access').textContent = extension.abilities.length
    ? `Can ${extension.abilities.join(', ')}`
    : '';
  const pin = part('.pin');
  pin.hidden = !extension.enabled;
  pin.textContent = extension.pinned ? 'Unpin' : 'Pin';
  pin.classList.toggle('pinned', Boolean(extension.pinned));
  pin.setAttribute('aria-pressed', extension.pinned ? 'true' : 'false');
  pin.setAttribute(
    'aria-label',
    extension.pinned
      ? `Unpin ${extension.name} from toolbar`
      : `Pin ${extension.name} to toolbar`
  );
  pin.title = extension.pinned
    ? 'Unpin from toolbar'
    : (meta.full
        ? `Toolbar full (max ${meta.maxPinned}) — unpin one first`
        : 'Pin to toolbar');
  pin.onclick = () => send(extension.pinned ? 'unpin' : 'pin', extension.key);

  part('.options').hidden = !extension.options || !extension.enabled;
  part('.options').onclick = () => send('options', extension.key);

  const remove = part('.remove');
  remove.onclick = () => {
    if (remove.classList.contains('armed')) {
      send('remove', extension.key);
      return;
    }
    remove.classList.add('armed');
    remove.textContent = 'Really remove?';
    setTimeout(() => {
      remove.classList.remove('armed');
      remove.textContent = 'Remove';
    }, CONFIRM_WINDOW);
  };

  const toggle = part('input');
  toggle.checked = extension.enabled;
  toggle.setAttribute('aria-label', `Turn ${extension.name} on or off`);
  toggle.onchange = () => send(toggle.checked ? 'enable' : 'disable', extension.key);
  return node;
};

channel.onmessage = ({ data }) => {
  const maxPinned = data.maxPinned ?? 5;
  const full = (data.pinnedCount ?? 0) >= maxPinned;
  list.replaceChildren(...data.extensions.map((extension) => row(extension, { full, maxPinned })));
  empty.hidden = data.extensions.length > 0;
  blocker.hidden = data.hasBlocker;
  update.disabled = data.checking;
  update.textContent = data.checking ? 'Checking…' : 'Check for Updates';
  note.textContent = data.note ?? '';
  note.hidden = !data.note;
  // Each space on a profile of its own has its own extensions.
  heading.textContent = data.space ? `Extensions in ${data.space}` : 'Extensions';
};

for (const button of document.querySelectorAll('[data-action]')) {
  button.onclick = () => send(button.dataset.action);
}

send('list');
