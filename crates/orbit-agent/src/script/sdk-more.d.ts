// Less common API (orbit.help("more")); the same runtime as the declarations above.
declare const orbit: { // continued
  space(opts?: string | { action?: string; space?: string; name?: string; profile?: string; theme?: string; enabled?: boolean }): Promise<any>;
  split(opts?: string | { action?: string; tab?: string; other_tab?: string; layout?: string; side?: string }): Promise<any>;
  pins(opts?: string | { action?: string; tab?: string; folder_id?: number | string; name?: string; space?: string }): Promise<any>;
  history(opts?: string | { action?: string; query?: string; url?: string; limit?: number }): Promise<any>;
  extensions(opts?: string | { action?: string; id?: string; enabled?: boolean; pinned?: boolean }): Promise<any>;
  downloads(opts?: string | { action?: string; id?: number | string; limit?: number; active_only?: boolean }): Promise<any>;
  task(opts?: string | Opts): Promise<any>;
  skill(name: string, params?: Opts): Promise<any>;
  skills: { list(): any[]; save(name: string, code: string, opts?: string | { description?: string; domains?: string[]; kind?: "general" | "login" | "poll" | "api" }): any; remove(name: string): any };
  cookiesDomains(opts?: string | { profile?: string; domain?: string; limit?: number }): Promise<any>;
  call(tool: string, args?: Opts): Promise<any>;
};
declare class Page { // continued
  // Playwright-style; each returns a Locator.
  getByRole(role: string, opts?: { name?: string }): Locator; getByLabel(label: string): Locator; getByPlaceholder(text: string): Locator;
  getByText(text: string, opts?: { exact?: boolean }): Locator; getByTestId(id: string): Locator;
  check(t: Target, o?: Opts); uncheck(t: Target, o?: Opts); selectOption(t: Target, values: string | string[], o?: Opts);
  textContent(t: Target): Promise<string | null>; innerText(t: Target): Promise<string | null>; inputValue(t: Target): Promise<string | null>;
  getAttribute(t: Target, name: string): Promise<string | null>; isVisible(t: Target): Promise<boolean>; content(): Promise<string>;
  waitForLoadState(state?: string, opts?: { timeout?: number }); waitForURL(url: string | RegExp, opts?: number | { timeout?: number }); waitForTimeout(ms: number);
  off(event: "dialog", fn: Function): Page;
  evaluate(fnOrExpr: Function | string, arg?: any, timeoutMs?: number): Promise<any>; // = eval
  keyDown(key, modifiers?); keyUp(key, modifiers?);
  mouse(action: string, x: number, y: number, opts?: Opts); mouseClick(x, y, opts?); mouseMove(x, y, opts?);
  mouseDown(x, y, opts?); mouseUp(x, y, opts?); mouseWheel(x, y, deltaX?, deltaY?, opts?);
  dragAndDrop(source: Ref | { x; y }, target: Ref | { x; y }, opts?: Opts);
  upload(ref: Ref, files: string | string[], opts?: Opts);
  setFiles(ref: Ref, files: string | string[], opts?: Opts);
  paste(text: string, html?: string);
  waitForDownload(opts?: Opts);
  pdf(pathOrOpts?: string | Opts);
  console(opts?: Opts); network(opts?: Opts); networkBody(requestId: string); exportHar(pathOrOpts?: string | Opts);
  blockUrls(urls: string | string[]); mockRoute(rules: Opts | Opts[]); clearNetworkRules();
  cdp(method: string, params?: Opts);
  cookies(urls?: string | string[]); setCookies(cookies: Opts | Opts[]); deleteCookies(nameOrOpts?: string | Opts); clearCookies();
  exportStorageState(); importStorageState(state: Opts);
  setAudioMuted(muted: boolean);
  findRef(snapshot: string, query: string | RegExp): Ref | null; findRefs(snapshot: string, query: string | RegExp): Ref[];
  webmcp: { list(): Promise<any>; call(name: string, args?: Opts): Promise<any> };
}
declare const fs: {
  readText(path: string): string; writeText(path: string, text: string); readJson(path: string): any;
  writeJson(path: string, value: any, pretty?: boolean); exists(path: string): boolean; mkdir(path: string); list(path: string): string[];
};
declare class Locator {
  locator(sub: string): Locator; nth(i: number): Locator; first(): Locator; last(): Locator; all(): Promise<Locator[]>;
  click(o?: Opts); fill(text: string, o?: Opts); type(text: string, o?: Opts); pressSequentially(text: string, o?: Opts); press(key: string, o?: Opts);
  select(values: string | string[], o?: Opts); selectOption(values: string | string[], o?: Opts); hover(o?: Opts); check(o?: Opts); uncheck(o?: Opts);
  count(): Promise<number>; textContent(): Promise<string | null>; innerText(): Promise<string | null>; inputValue(): Promise<string | null>;
  getAttribute(name: string): Promise<string | null>; isVisible(): Promise<boolean>; isChecked(): Promise<boolean>; isEnabled(): Promise<boolean>;
  allTextContents(): Promise<string[]>; allInnerTexts(): Promise<string[]>; waitFor(o?: { state?: "visible" | "hidden"; timeout?: number });
}
