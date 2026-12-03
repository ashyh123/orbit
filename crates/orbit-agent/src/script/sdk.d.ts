type Ref = string;    // a ref from page.snapshot(), such as "e12"
type Target = string; // a Ref, or a locator: "text=Sign in" | "role:button[name='Go']" | "css:#q" | "href:/docs"
type Opts = object;   // extra arguments of the MCP tool with the same name
declare const orbit: {
  open(url: string, opts?: { new_tab?: boolean; name?: string; profile?: string; space?: string }): Promise<Page>;
  tabs(): Promise<Page[]>;
  page(tabId: string): Page;
  spaces(): Promise<any>;
  space(opts?: string | { action?: "info" | "list_tabs" | "create" | "rename" | "delete" | "set_theme" | "suspend" | "wake" | "set_adblock"; space?: string; name?: string; profile?: string; theme?: string; enabled?: boolean }): Promise<any>;
  split(opts?: string | { action?: "status" | "join" | "add" | "remove" | "set_layout" | "separate"; tab?: string; other_tab?: string; layout?: "single" | "cols2" | "cols3" | "main_stack" | "grid2x2"; side?: "left" | "right" }): Promise<any>;
  pins(opts?: string | { action?: "list" | "pin" | "unpin" | "favorite" | "unfavorite" | "folder_create" | "folder_move" | "folder_delete"; tab?: string; folder_id?: number | string; name?: string; space?: string }): Promise<any>;
  history(opts?: string | { action?: "recent" | "search" | "forget"; query?: string; url?: string; limit?: number }): Promise<any>;
  extensions(opts?: string | { action?: "list" | "info" | "set_enabled" | "pin"; id?: string; enabled?: boolean; pinned?: boolean }): Promise<any>;
  downloads(opts?: string | { action?: "list" | "pause" | "resume" | "cancel" | "reveal" | "forget"; id?: number | string; limit?: number; active_only?: boolean }): Promise<any>;
  switchSpace(space: string, reason: string): Promise<any>;
  takeOver(reason: string | ({ reason: string } & Opts), space?: string | { space?: string; window_id?: string; space_id?: string; tab_id?: string }): Promise<any>;
  handOff(reason: string, opts?: { non_blocking?: boolean }): Promise<any>;
  waitForControl(timeoutMs?: number): Promise<any>;
  task(opts?: string | Opts): Promise<any>;
  release(opts?: string | { summary?: string; close?: boolean; keep?: "all" | (Page | string)[]; name?: string; present?: "notify" | "switch" | "silent" }): Promise<any>;
  call(tool: string, args?: Opts): Promise<any>; // any Orbit MCP tool by name
};
declare class Page { // every method returns a Promise; await it
  id: string; title?: string; url?: string;
  goto(url: string); back(); forward(); reload(); close();
  snapshot(opts?: { diff?: boolean; compact?: boolean; fold_lists?: boolean; max_bytes?: number } & Opts): Promise<string>; diff(opts?: Opts): Promise<string>;
  read(): Promise<string>; // page text
  click(t: Target, opts?: Opts); hover(t: Target, opts?: Opts);
  type(t: Target, text: string, opts?: Opts); // type(text) alone types into the focused element
  fill(t: Target, text: string, opts?: Opts); // type with clear: true
  select(t: Target, values: string | string[], opts?: Opts);
  locator(expr: string, opts?: Opts): { click(o?); type(text, o?); select(values, o?); hover(o?); waitFor(o?) };
  press(key: string, modifiers?: string | string[], opts?: Opts); keyDown(key, modifiers?); keyUp(key, modifiers?);
  mouse(action: string, x: number, y: number, opts?: Opts); mouseClick(x, y, opts?); mouseMove(x, y, opts?);
  mouseDown(x, y, opts?); mouseUp(x, y, opts?); mouseWheel(x, y, deltaX?, deltaY?, opts?);
  dragAndDrop(source: Ref | { x; y }, target: Ref | { x; y }, opts?: Opts);
  upload(ref: Ref, files: string | string[], opts?: Opts); // or upload(files[], opts?); setFiles(...) is the same
  setFiles(ref: Ref, files: string | string[], opts?: Opts);
  scroll(opts?: { ref?: Ref } & Opts); paste(text: string, html?: string);
  wait(opts: Opts); waitForText(text: string, timeoutMs?: number); waitForUrl(value: string, timeoutMs?: number);
  waitForSelector(css: string, opts?: number | { state?: string; timeout_ms?: number });
  waitForFunction(fn: Function | string, arg?: any, opts?: number | Opts);
  waitForNetworkIdle(timeoutMs?: number); waitForLoad(timeoutMs?: number); waitForDownload(opts?: Opts);
  eval(fnOrExpr: Function | string, arg?: any, timeoutMs?: number): Promise<any>; // runs in the page; fn is serialized, so pass data via arg, not closures
  fetch(url: string, opts?: Opts); screenshot(opts?: Opts); pdf(pathOrOpts?: string | Opts);
  console(opts?: Opts); network(opts?: Opts); networkBody(requestId: string); exportHar(pathOrOpts?: string | Opts);
  blockUrls(urls: string | string[]); mockRoute(rules: Opts | Opts[]); clearNetworkRules();
  cdp(method: string, params?: Opts);
  cookies(urls?: string | string[]); setCookies(cookies: Opts | Opts[]); deleteCookies(nameOrOpts?: string | Opts); clearCookies();
  exportStorageState(); importStorageState(state: Opts);
  setAudioMuted(muted: boolean); dialog(accept?: boolean, promptText?: string);
  findRef(snapshot: string, query: string | RegExp): Ref | null; findRefs(snapshot: string, query: string | RegExp): Ref[];
}
declare function findRef(snapshot: string, query: string | RegExp): Ref | null; // first matching line's ref; exact, then case-insensitive
declare function findRefs(snapshot: string, query: string | RegExp): Ref[];
declare function sleep(ms: number): Promise<void>;
declare const fs: { // synchronous, local disk
  readText(path: string): string; writeText(path: string, text: string); readJson(path: string): any;
  writeJson(path: string, value: any, pretty?: boolean); exists(path: string): boolean; mkdir(path: string); list(path: string): string[];
};
declare function env(key: string): string | undefined;
declare function cwd(): string;
// Also global: console.log/info/warn/error (returned as logs), URL, URLSearchParams, atob, btoa.
// A failed call throws OrbitError { code, message }, code such as "stale_ref", "paused", "stopped".
