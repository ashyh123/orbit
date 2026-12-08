// The Downloads page. File names and addresses come from websites, and buttons
// only ever name a download by the browser's own key.
const list = document.getElementById('list');
const empty = document.getElementById('empty');
const clear = document.getElementById('clear');
let latestDownloads = [];

const I18N = {
  title: ['下载', 'Downloads'],
  heading: ['下载', 'Downloads'],
  clear: ['清空列表', 'Clear List'],
  empty: ['暂无下载内容。', 'Nothing downloaded yet.'],
};

const button = (label, action, key) => {
  const node = orbit.node('button', '', label);
  node.onclick = () => orbit.send(action, { key });
  return node;
};

const controls = ({ key, state }) => {
  if (state === 'active') return [button(orbit.t('暂停', 'Pause'), 'pause', key), button(orbit.t('取消', 'Cancel'), 'cancel', key)];
  if (state === 'paused') return [button(orbit.t('继续', 'Resume'), 'resume', key), button(orbit.t('取消', 'Cancel'), 'cancel', key)];
  if (state === 'complete') return [button(orbit.t('打开', 'Open'), 'open', key), button(orbit.t('在“访达”中显示', 'Show in Finder'), 'reveal', key), button(orbit.t('移除', 'Remove'), 'forget', key)];
  return [button(orbit.t('移除', 'Remove'), 'forget', key)];
};

const row = (item) => {
  const node = orbit.node('div', 'row');
  const about = orbit.node('div');
  about.append(orbit.node('div', 'title', item.name), orbit.node('p', 'note', item.status));
  if ((item.state === 'active' || item.state === 'paused') && item.total > 0) {
    const bar = orbit.node('progress');
    bar.max = item.total;
    bar.value = item.received;
    about.append(bar);
  }
  node.append(about, ...controls(item));
  return node;
};

const render = (downloads) => {
  list.replaceChildren(...downloads.map(row));
  list.hidden = downloads.length === 0;
  empty.hidden = downloads.length > 0;
  clear.hidden = !downloads.some(({ state }) => state !== 'active' && state !== 'paused');
};

orbit.onLang(() => {
  orbit.applyI18n(I18N);
  if (latestDownloads.length) render(latestDownloads);
});

orbit.listen(({ downloads }) => {
  latestDownloads = downloads;
  render(downloads);
});

clear.onclick = () => orbit.send('forget-finished');
orbit.send('load');
