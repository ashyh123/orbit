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
let lastData = null;

const I18N = {
  title: ['扩展', 'Extensions'],
  folder: ['从文件夹添加', 'Add from Folder'],
  store: ['获取扩展', 'Get Extensions'],
  profileNote: [
    '关闭扩展会立即在主配置中生效；若某个扩展已在独立配置的空间中运行，则需重启 {{short_name}} 后才会关闭。',
    'Turning an extension off takes effect in the Main profile now. Where one reached a Space with its own profile, it stays on there until {{short_name}} restarts.',
  ],
  empty: ['暂无扩展，可前往 Chrome 应用商店获取。', 'No extensions yet. Get some from the Chrome Web Store.'],
  ublock: ['安装 uBlock Origin Lite', 'Install uBlock Origin Lite'],
  options: ['选项', 'Options'],
  remove: ['移除', 'Remove'],
};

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
    ? orbit.t(`可${extension.abilities.join('、')}`, `Can ${extension.abilities.join(', ')}`)
    : '';
  const pin = part('.pin');
  pin.hidden = !extension.enabled;
  pin.textContent = extension.pinned ? orbit.t('取消固定', 'Unpin') : orbit.t('固定', 'Pin');
  pin.classList.toggle('pinned', Boolean(extension.pinned));
  pin.setAttribute('aria-pressed', extension.pinned ? 'true' : 'false');
  pin.setAttribute(
    'aria-label',
    extension.pinned
      ? orbit.t(`从工具栏取消固定 ${extension.name}`, `Unpin ${extension.name} from toolbar`)
      : orbit.t(`将 ${extension.name} 固定到工具栏`, `Pin ${extension.name} to toolbar`)
  );
  pin.title = extension.pinned
    ? orbit.t('从工具栏取消固定', 'Unpin from toolbar')
    : (meta.full
        ? orbit.t(`工具栏已满（最多 ${meta.maxPinned} 个）— 请先取消固定一个`, `Toolbar full (max ${meta.maxPinned}) — unpin one first`)
        : orbit.t('固定到工具栏', 'Pin to toolbar'));
  pin.onclick = () => send(extension.pinned ? 'unpin' : 'pin', extension.key);

  part('.options').textContent = orbit.t('选项', 'Options');
  part('.options').hidden = !extension.options || !extension.enabled;
  part('.options').onclick = () => send('options', extension.key);

  const remove = part('.remove');
  remove.textContent = orbit.t('移除', 'Remove');
  remove.onclick = () => {
    if (remove.classList.contains('armed')) {
      send('remove', extension.key);
      return;
    }
    remove.classList.add('armed');
    remove.textContent = orbit.t('确定移除？', 'Really remove?');
    setTimeout(() => {
      remove.classList.remove('armed');
      remove.textContent = orbit.t('移除', 'Remove');
    }, CONFIRM_WINDOW);
  };

  const toggle = part('input');
  toggle.checked = extension.enabled;
  toggle.setAttribute('aria-label', orbit.t(`开启或关闭 ${extension.name}`, `Turn ${extension.name} on or off`));
  toggle.onchange = () => send(toggle.checked ? 'enable' : 'disable', extension.key);
  return node;
};

const render = (data) => {
  const maxPinned = data.maxPinned ?? 5;
  const full = (data.pinnedCount ?? 0) >= maxPinned;
  list.replaceChildren(...data.extensions.map((extension) => row(extension, { full, maxPinned })));
  empty.hidden = data.extensions.length > 0;
  blocker.hidden = data.hasBlocker;
  update.disabled = data.checking;
  update.textContent = data.checking ? orbit.t('正在检查…', 'Checking…') : orbit.t('检查更新', 'Check for Updates');
  note.textContent = data.note ?? '';
  note.hidden = !data.note;
  // Each space on a profile of its own has its own extensions.
  heading.textContent = data.space
    ? orbit.t(`${data.space} 中的扩展`, `Extensions in ${data.space}`)
    : orbit.t('扩展', 'Extensions');
};

orbit.onLang(() => {
  orbit.applyI18n(I18N);
  if (lastData) render(lastData);
  else {
    update.textContent = orbit.t('检查更新', 'Check for Updates');
    heading.textContent = orbit.t('扩展', 'Extensions');
  }
});

channel.onmessage = ({ data }) => {
  lastData = data;
  render(data);
};

for (const button of document.querySelectorAll('[data-action]')) {
  button.onclick = () => send(button.dataset.action);
}

send('list');
