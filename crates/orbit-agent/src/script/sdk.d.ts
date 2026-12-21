type Ref = string;
type Target = string; // Ref ("e4"), a snapshot line ('button "Go"'), a css selector, or "text=..." | "role:button[name='Go']" | "css:#q" | "href:/..."
type Mode = "auto" | "trusted" | "fast";
type Opts = object;
declare const orbit: {
  // reuses tab on url unless new_tab: true
  open(url: string, opts?: { new_tab?: boolean; name?: string; profile?: string; profile_mode?: "ephemeral" | "persistent" | "clone_space"; source_space_id?: string; space?: string; task_id?: string; vault?: "none" | "read_only" }): Promise<Page>;
  tabs(): Promise<Page[]>; pages(): Promise<Page[]>; // same
  page(tabId: string): Page;
  spaces(): Promise<any>;
  switchSpace(space: string, reason: string): Promise<any>;
  takeOver(reason: string | Opts, space?: string | Opts): Promise<any>;
  handOff(reason: string, opts?: { non_blocking?: boolean; kind?: string; tab?: Page | string }): Promise<any>;
  waitForControl(timeoutMsOrOpts?: number | { max_checks?: number; poll_interval_ms?: number; timeout_ms?: number }): Promise<{ resumed: boolean; text: string; checks?: number; max_checks?: number; should_stop?: boolean }>;
  release(opts?: string | { summary?: string; close?: boolean; keep?: "all" | (Page | string)[]; name?: string; present?: "notify" | "switch" | "silent" }): Promise<any>;
  task(actionOrOpts?: string | { action?: "list" | "create" | "claim" | "detach" | "close"; task_id?: string; label?: string; keep?: "all" | (Page | string)[] }): Promise<any>;
  context(opts?: string | { profile?: string; domain?: string; limit?: number }): Promise<{ spaces: any[]; profiles: string[]; domains: any[]; vault: any }>;
  collect(urlOrUrls: string | string[], opts?: { mode?: "auto" | "page" | "apis" | "fetch"; profile?: string; profile_mode?: string; source_space_id?: string; vault?: "none" | "read_only"; auth?: "detect" | "handoff"; keep_open?: boolean; deliver?: { url: string; headers?: Opts; secret?: string; timeout_ms?: number; max_retries?: number } }): Promise<any>;
  deliver(url: string, payload: any, opts?: { headers?: Opts; secret?: string; timeout_ms?: number; max_retries?: number }): any;
  auth: { list(opts?: string | { domain?: string }): Promise<any>; status(): Promise<any> };
  help(topic?: string): string; // orbit.help("more"): mouse, upload, cookies, network, cdp, pdf, webmcp, fs, auth, collect, deliver, space/split/pins/history/extensions/downloads/task/skill
};
declare class Page { // methods return Promise
  id: string; title?: string; url?: string; loading?: boolean; showing?: boolean; // props (not fns), auto-updated
  goto(url: string); back(); forward(); reload(); close();
  snapshot(opts?: { scope?: "viewport" | "full"; compact?: boolean; max_bytes?: number } & Opts): Promise<string>; // a string of '- role "name" [ref=e4]' lines
  diff(opts?: Opts): Promise<string>;
  describe(): Promise<any>; // { forms, collections, alerts, dialogs, actions }
  collections(opts?: Opts): Promise<any>; // { tables, pagination, jsonLd }
  changes(): Promise<any>; // delta since last snapshot/action ({ alerts, errors, enabled, appeared_buttons, ... })
  read(): Promise<string>; // the page's text, a string
  click(t: Target, opts?: { mode?: Mode; settle?: boolean; changes?: boolean } & Opts); // next read auto-waits; settle:false skips
  hover(t: Target, opts?: Opts);
  type(t: Target, text: string, opts?: { mode?: Mode } & Opts);
  fill(t: Target, text: string, opts?: { mode?: Mode } & Opts); // Target or label; clears first
  // Form keys are labels/Target, radio=option, checkbox=bool. Returns { ok, filled, submitted, not_filled?, errors?, status?, dialog?, text }.
  fill(fields: Record<string, string | boolean | string[]>, opts?: { submit?: string; dialog?: "accept" | "dismiss"; mode?: Mode; submitMode?: Mode } & Opts): Promise<any>; // handles inputs, selects, switches, comboboxes, autocomplete & hidden tabs/steps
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
  // signed-in fetch; reply { status, ok, url, body, text(), json() }
  fetch(url: string, opts?: Opts); fetchAll(requests: (string | { url: string; method?: string; body?: string })[], opts?: { concurrency?: number }): Promise<{ results: any[] }>; // raw strings; for multi-page HTML prefer p.eval + DOMParser or p.apis()
  apis(opts?: string | Opts): Promise<any>; // endpoints the page called
  dialog(accept?: boolean, promptText?: string); // pass true or false after checking the message
  on(event: "dialog", fn: (d: any) => any): Page; once(event: "dialog", fn: (d: any) => any): Page; // inspect d.message() before deciding
  screenshot(opts?: Opts);
  authState(): Promise<{ authenticated: boolean; state: string; reason: string; url: string; title: string }>;
  ensureAuth(opts?: { credentialId?: string; autoLogin?: boolean; handoff?: boolean; reason?: string; kind?: string; timeout_ms?: number }): Promise<any>;
  auth: { list(opts?: string | { domain?: string }): Promise<any>; status(): Promise<any>; login(id: string, opts?: Opts): Promise<any>; fill(id: string, field: "username" | "password" | "totp", opts?: Opts): Promise<any> };
}
declare function findRef(snapshot: string, query: string | RegExp): Ref | null;
declare function findRefs(snapshot: string, query: string | RegExp): Ref[];
declare function sleep(ms: number): Promise<void>; // prefer page.waitFor*()
declare function env(key: string): string | undefined;
declare function cwd(): string;
// Globals: console.log/info/warn/error, fs, URL, URLSearchParams, atob, btoa. Throws OrbitError { code, message }.
