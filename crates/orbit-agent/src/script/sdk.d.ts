type Ref = string;
type Target = string; // Ref ("e4"), a snapshot line ('button "Go"'), a css selector, or "text=..." | "role:button[name='Go']" | "css:#q" | "href:/..."
type Mode = "auto" | "trusted" | "fast";
type Opts = object;
declare const orbit: {
  // Returns the tab already showing `url` in your session if there is one; new_tab: true opens another.
  open(url: string, opts?: { new_tab?: boolean; name?: string; profile?: string; space?: string }): Promise<Page>;
  tabs(): Promise<Page[]>; pages(): Promise<Page[]>; // same
  page(tabId: string): Page;
  spaces(): Promise<any>;
  switchSpace(space: string, reason: string): Promise<any>;
  takeOver(reason: string | Opts, space?: string | Opts): Promise<any>;
  handOff(reason: string, opts?: { non_blocking?: boolean }): Promise<any>;
  waitForControl(timeoutMs?: number): Promise<any>;
  release(opts?: string | { summary?: string; close?: boolean; keep?: "all" | (Page | string)[]; name?: string; present?: "notify" | "switch" | "silent" }): Promise<any>;
  help(topic?: string): string; // orbit.help("more"): mouse, upload, cookies, network, cdp, pdf, dialog, webmcp, fs, space/split/pins/history/extensions/downloads/task/skill
};
declare class Page { // methods return Promise
  id: string; title?: string; url?: string; loading?: boolean; showing?: boolean; // updated by nav/snapshot/read/wait
  goto(url: string); back(); forward(); reload(); close();
  snapshot(opts?: { scope?: "viewport" | "full"; compact?: boolean; max_bytes?: number } & Opts): Promise<string>; // a string of '- role "name" [ref=e4]' lines
  diff(opts?: Opts): Promise<string>;
  read(): Promise<string>; // the page's text, a string
  click(t: Target, opts?: { mode?: Mode; settle?: boolean } & Opts); // the next read waits for the requests it started (settle: false skips) hover(t: Target, opts?: Opts);
  type(t: Target, text: string, opts?: { mode?: Mode } & Opts);
  fill(t: Target, text: string, opts?: { mode?: Mode } & Opts);
  // Whole form, tabs/steps included (it opens them): keys are labels (or Target), radio = option, checkbox = bool. Answers { filled, not_filled?, errors?, status?, text }.
  fill(fields: Record<string, string | boolean | string[]>, opts?: { submit?: string; mode?: Mode; submitMode?: Mode } & Opts): Promise<any>;
  select(t: Target, values: string | string[], opts?: Opts);
  batch(steps: { tool: string; args?: Opts }[], opts?: { mode?: Mode } & Opts): Promise<any>;
  locator(expr: string, opts?: Opts): Locator; // bare selector = css; also getByRole/getByLabel/getByText (help("more"))
  press(key: string, modifiers?: string | string[], opts?: Opts);
  scroll(opts?: { ref?: Ref } & Opts);
  wait(opts: Opts); waitForText(text: string, timeoutMs?: number); waitForUrl(value: string, timeoutMs?: number);
  waitForSelector(css: string, opts?: number | { state?: string; timeout_ms?: number; timeoutMs?: number });
  waitForFunction(fn: Function | string, arg?: any, opts?: number | Opts);
  waitForNetworkIdle(timeoutMs?: number); waitForLoad(timeoutMs?: number);
  watch(conditions: { kind: "selector" | "text" | "url" | "attribute" | "network"; value: string; state?: string; attribute?: string; expected?: string }[], opts?: number | { timeout_ms?: number; timeoutMs?: number }): Promise<any>;
  eval(fnOrExpr: Function | string, arg?: any, timeoutMs?: number): Promise<any>;
  // fetch/fetchAll run in the page's signed-in session; each answers { status, ok, url, body, text(), json() }.
  fetch(url: string, opts?: Opts); fetchAll(requests: { url: string; method?: string; body?: string }[], opts?: { concurrency?: number }): Promise<any>;
  apis(opts?: string | Opts): Promise<any>; // endpoints the page called
  screenshot(opts?: Opts);
}
declare function findRef(snapshot: string, query: string | RegExp): Ref | null;
declare function findRefs(snapshot: string, query: string | RegExp): Ref[];
declare function sleep(ms: number): Promise<void>; // prefer page.waitFor*()
declare function env(key: string): string | undefined;
declare function cwd(): string;
// Globals: console.log/info/warn/error, fs, URL, URLSearchParams, atob, btoa. Throws OrbitError { code, message }.
