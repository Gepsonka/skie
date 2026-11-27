// Runs once per extension, inside that extension's own QuickJS context.
// Implements a subset of the `@podman-desktop/api` surface on top of one native bridge: host(name, json) -> json.
(function (host, platform, extensionPath) {
  'use strict';
  const call = (name, args) => {
    const r = JSON.parse(host(name, JSON.stringify(args === undefined ? null : args)));
    if (r && r.err !== undefined) throw new Error(r.err);
    return r.ok;
  };

  const commands = new Map();

  class Disposable {
    constructor(fn) { this._fn = fn; }
    dispose() { if (this._fn) { const f = this._fn; this._fn = undefined; f(); } }
    static from(...ds) { return new Disposable(() => ds.forEach((d) => d && d.dispose && d.dispose())); }
  }

  class EventEmitter {
    constructor() {
      this._l = [];
      this.event = (listener) => {
        this._l.push(listener);
        return new Disposable(() => { this._l = this._l.filter((x) => x !== listener); });
      };
    }
    fire(e) { this._l.slice().forEach((l) => l(e)); }
    dispose() { this._l = []; }
  }

  const message = (level) => (text) => { call('message', { level, text: String(text) }); return Promise.resolve(undefined); };
  const engine = (name) => (...args) => Promise.resolve(call(name, { id: args[args.length - 1], args }));

  let statusBarCounter = 0;
  const api = {
    Disposable,
    EventEmitter,
    version: '1.0.0',
    commands: {
      registerCommand(id, callback) {
        commands.set(id, callback);
        call('registerCommand', { id });
        return new Disposable(() => { commands.delete(id); call('unregisterCommand', { id }); });
      },
      executeCommand(id, ...args) {
        const cb = commands.get(id);
        if (!cb) return Promise.reject(new Error('command not found: ' + id));
        try { return Promise.resolve(cb(...args)); } catch (e) { return Promise.reject(e); }
      },
      getCommands() { return Promise.resolve([...commands.keys()]); },
    },
    window: {
      showInformationMessage: message('info'),
      showWarningMessage: message('warning'),
      showErrorMessage: message('error'),
      createStatusBarItem() {
        const id = 'sb' + (++statusBarCounter);
        const item = {
          text: '', tooltip: '',
          show() { call('statusBar', { id, text: item.text, tooltip: item.tooltip, visible: true }); },
          hide() { call('statusBar', { id, text: item.text, tooltip: item.tooltip, visible: false }); },
          dispose() { item.hide(); },
        };
        return item;
      },
    },
    containerEngine: {
      listContainers: () => Promise.resolve(call('listContainers')),
      listImages: () => Promise.resolve(call('listImages')),
      listPods: () => Promise.resolve(call('listPods')),
      listVolumes: () => Promise.resolve(call('listVolumes')),
      listNetworks: () => Promise.resolve(call('listNetworks')),
      startContainer: engine('startContainer'),
      stopContainer: engine('stopContainer'),
      restartContainer: engine('restartContainer'),
      deleteContainer: engine('deleteContainer'),
      pullImage: (_provider, reference) => Promise.resolve(call('pullImage', { reference })),
    },
    env: {
      isMac: platform === 'macos', isLinux: platform === 'linux', isWindows: platform === 'windows',
      openExternal: (uri) => { call('openExternal', { uri: String(uri) }); return Promise.resolve(true); },
    },
    configuration: {
      getConfiguration() { return { get: (_k, d) => d, has: () => false, update: () => Promise.resolve() }; },
    },
  };

  const log = (level) => (...a) => call('log', { level, text: a.map((x) => (typeof x === 'string' ? x : JSON.stringify(x))).join(' ') });
  globalThis.console = { log: log('log'), info: log('info'), warn: log('warn'), error: log('error'), debug: log('debug') };

  const join = (...p) => p.filter(Boolean).join('/').replace(/\/+/g, '/');
  const nodePath = {
    sep: '/', join, resolve: join,
    basename: (p) => String(p).split('/').filter(Boolean).pop() || '',
    dirname: (p) => String(p).split('/').slice(0, -1).join('/') || '/',
    extname: (p) => { const m = /\.[^./]+$/.exec(String(p)); return m ? m[0] : ''; },
  };

  function req(name) {
    if (name === '@podman-desktop/api') return api;
    if (name === 'path' || name === 'node:path') return nodePath;
    throw new Error("module '" + name + "' is not available in the Skie extension host");
  }

  let mod;
  const ctx = { subscriptions: [], extensionUri: { fsPath: extensionPath, path: extensionPath }, storagePath: extensionPath };
  return {
    load(source) {
      mod = { exports: {} };
      new Function('exports', 'module', 'require', '__dirname', '__filename', source)(
        mod.exports, mod, req, extensionPath, extensionPath + '/main.js');
    },
    activate() {
      const ext = mod.exports;
      if (typeof ext.activate !== 'function') return;
      const r = ext.activate(ctx);
      if (r && typeof r.then === 'function') {
        r.then(undefined, (e) => call('activationFailed', { message: String((e && e.message) || e) }));
      }
    },
    deactivate() {
      try { if (mod && typeof mod.exports.deactivate === 'function') mod.exports.deactivate(); } finally {
        ctx.subscriptions.forEach((d) => d && d.dispose && d.dispose());
        ctx.subscriptions.length = 0;
      }
    },
    execute(id) {
      api.commands.executeCommand(id).then(undefined, (e) => call('commandFailed', { message: String((e && e.message) || e) }));
    },
  };
})
