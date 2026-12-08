// The About page. Its two buttons ask the browser to show a notice file it
// carries in its bundle; the browser picks the file, the page only names
// which one, through `orbit.send` to `on_page_request` in pages.rs.
const $ = (id) => document.getElementById(id);

const I18N = {
  title: ['关于 {{short_name}}', 'About {{short_name}}'],
  version: ['版本', 'Version'],
  license: ['许可证', 'License'],
  source: ['源代码', 'Source code'],
  website: ['官方网站', 'Website'],
  noticesHeading: ['第三方声明', 'Third-party notices'],
  depCef: ['Chromium 与 Chromium Embedded Framework (CEF)', 'Chromium and the Chromium Embedded Framework (CEF)'],
  depGpui: ['gpui（来自 Zed 编辑器）', 'gpui, from the Zed editor'],
  depFfmpeg: ['FFmpeg（内置于 Chromium）', 'FFmpeg, inside Chromium'],
  depCldr: ['Emoji 名称（来自 Unicode CLDR）', 'Emoji names, from Unicode CLDR'],
  noticesRow: ['第三方声明', 'Third-party notices'],
  noticesNote: ['{{short_name}} 所用全部 Rust crate 及上述组件的完整许可证。', 'Every Rust crate in {{short_name}} and the parts above, with their licenses in full.'],
  creditsRow: ['Chromium 致谢', 'Chromium credits'],
  creditsNote: ['Chromium 内置开源项目及其许可证。', 'The open-source projects inside Chromium, with their licenses.'],
  show: ['查看', 'Show'],
};

orbit.onLang(() => orbit.applyI18n(I18N));

// No address for the source until it is public (`SOURCE_URL` in brand.rs).
const source = $('source-row');
if (!source.querySelector('a').getAttribute('href')) source.hidden = true;

$('notices').onclick = () => orbit.send('notices', { which: 'third-party' });
$('credits').onclick = () => orbit.send('notices', { which: 'chromium' });
