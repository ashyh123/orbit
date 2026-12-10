type Ref = string;
type Target = string; // Ref or "text=..." | "role:..." | "css:#q" | "href:/..."
type Mode = "auto" | "trusted" | "fast";
type Opts = object;
declare const orbit: {
  open(url: string, opts?: { new_tab?: boolean; name?: string; profile?: string; space?: string }): Promise<Page>;
  tabs(): Promise<Page[]>;
  page(tabId: string): Page;
  spaces(): Promise<any>;
  space(opts?: string | { action?: string; space?: string; name?: string; profile?: string; theme?: string; enabled?: boolean }): Promise<any>;
  split(opts?: string | { action?: string; tab?: string; other_tab?: string; layout?: string; side?: string }): Promise<any>;
  pins(opts?: string | { action?: string; tab?: string; folder_id?: number | string; name?: string; space?: string }): Promise<any>;
  history(opts?: string | { action?: string; query?: string; url?: string; limit?: number }): Promise<any>;
  extensions(opts?: string | { action?: string; id?: string; enabled?: boolean; pinned?: boolean }): Promise<any>;
  downloads(opts?: string | { action?: string; id?: number | string; limit?: number; active_only?: boolean }): Promise<any>;
  switchSpace(space: string, reason: string): Promise<any>;
  takeOver(reason: string | Opts, space?: string | Opts): Promise<any>;
  handOff(reason: string, opts?: { non_blocking?: boolean }): Promise<any>;
  waitForControl(timeoutMs?: number): Promise<any>;
  task(opts?: string | Opts): Promise<any>;
  release(opts?: string | { summary?: string; close?: boolean; keep?: "all" | (Page | string)[]; name?: string; present?: "notify" | "switch" | "silent" }): Promise<any>;
  skill(name: string, params?: Opts): Promise<any>;
  skills: { list(): any[]; save(name: string, code: string, opts?: Opts): any; remove(name: string): any };
  help(topic?: string): string;
  call(tool: string, args?: Opts): Promise<any>;
};
declare class Page { // methods return Promise
  id: string; title?: string; url?: string; loading?: boolean; showing?: boolean; // updated by nav/snapshot/read/wait
  goto(url: string); back(); forward(); reload(); close();
  snapshot(opts?: { diff?: boolean; compact?: boolean; fold_lists?: boolean; max_bytes?: number } & Opts): Promise<string>; diff(opts?: Opts): Promise<string>;
  read(): Promise<string>;
  click(t: Target, opts?: { mode?: Mode } & Opts); hover(t: Target, opts?: Opts);
  type(t: Target, text: string, opts?: { mode?: Mode } & Opts);
  fill(t: Target, text: string, opts?: { mode?: Mode } & Opts);
  fill(fields: Record<Target, string | string[]>, opts?: { submit?: Target; mode?: Mode; submitMode?: Mode } & Opts): Promise<any>;
  select(t: Target, values: string | string[], opts?: Opts);
  batch(steps: { tool: string; args?: Opts }[], opts?: { mode?: Mode } & Opts): Promise<any>;
  locator(expr: string, opts?: Opts): { click(o?); type(text, o?); select(values, o?); hover(o?); waitFor(o?) };
  press(key: string, modifiers?: string | string[], opts?: Opts); keyDown(key, modifiers?); keyUp(key, modifiers?);
  mouse(action: string, x: number, y: number, opts?: Opts); mouseClick(x, y, opts?); mouseMove(x, y, opts?);
  mouseDown(x, y, opts?); mouseUp(x, y, opts?); mouseWheel(x, y, deltaX?, deltaY?, opts?);
  dragAndDrop(source: Ref | { x; y }, target: Ref | { x; y }, opts?: Opts);
  upload(ref: Ref, files: string | string[], opts?: Opts);
  setFiles(ref: Ref, files: string | string[], opts?: Opts);
  scroll(opts?: { ref?: Ref } & Opts); paste(text: string, html?: string);
  wait(opts: Opts); waitForText(text: string, timeoutMs?: number); waitForUrl(value: string, timeoutMs?: number);
  waitForSelector(css: string, opts?: number | { state?: string; timeout_ms?: number; timeoutMs?: number });
  waitForFunction(fn: Function | string, arg?: any, opts?: number | Opts);
  waitForNetworkIdle(timeoutMs?: number); waitForLoad(timeoutMs?: number); waitForDownload(opts?: Opts);
  watch(conditions: { kind: "selector" | "text" | "url" | "attribute" | "network"; value: string; state?: string; attribute?: string; expected?: string }[], opts?: number | { timeout_ms?: number; timeoutMs?: number }): Promise<any>;
  eval(fnOrExpr: Function | string, arg?: any, timeoutMs?: number): Promise<any>;
  fetch(url: string, opts?: Opts); fetchAll(requests: Opts[], opts?: Opts): Promise<any>;
  screenshot(opts?: Opts); pdf(pathOrOpts?: string | Opts);
  console(opts?: Opts); network(opts?: Opts); apis(opts?: string | Opts): Promise<any>; networkBody(requestId: string); exportHar(pathOrOpts?: string | Opts);
  blockUrls(urls: string | string[]); mockRoute(rules: Opts | Opts[]); clearNetworkRules();
  cdp(method: string, params?: Opts);
  cookies(urls?: string | string[]); setCookies(cookies: Opts | Opts[]); deleteCookies(nameOrOpts?: string | Opts); clearCookies();
  exportStorageState(); importStorageState(state: Opts);
  setAudioMuted(muted: boolean); dialog(accept?: boolean, promptText?: string);
  findRef(snapshot: string, query: string | RegExp): Ref | null; findRefs(snapshot: string, query: string | RegExp): Ref[];
  webmcp: { list(): Promise<any>; call(name: string, args?: Opts): Promise<any> };
}
declare function findRef(snapshot: string, query: string | RegExp): Ref | null;
declare function findRefs(snapshot: string, query: string | RegExp): Ref[];
declare function sleep(ms: number): Promise<void>;
declare const fs: {
  readText(path: string): string; writeText(path: string, text: string); readJson(path: string): any;
  writeJson(path: string, value: any, pretty?: boolean); exists(path: string): boolean; mkdir(path: string); list(path: string): string[];
};
declare function env(key: string): string | undefined;
declare function cwd(): string;
// Globals: console.log/info/warn/error, URL, URLSearchParams, atob, btoa. Throws OrbitError { code, message }.
