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

  const lifecycles = new Map();
  const configEvents = new EventEmitter();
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
          text: '', tooltip: '', command: '',
          show() { call('statusBar', { id, text: item.text, tooltip: item.tooltip, command: item.command || '', visible: true }); },
          hide() { call('statusBar', { id, text: item.text, tooltip: item.tooltip, command: item.command || '', visible: false }); },
          dispose() { item.hide(); },
        };
        return item;
      },
    },
    tray: {
      // Adds (or, for an existing id, replaces) an entry in the system tray menu. Clicking it runs
      // `command` (default: the id). `update({...})` changes it later; `dispose()` removes it.
      registerMenuItem(item) {
        const state = Object.assign({ id: '', label: '', enabled: true, visible: true, command: '' }, item || {});
        const id = String(state.id);
        const send = () => call('trayItem', {
          id,
          label: String(state.label),
          enabled: state.enabled !== false,
          checked: state.checked === undefined || state.checked === null ? null : !!state.checked,
          command: String(state.command || id),
          visible: state.visible !== false,
        });
        send();
        const handle = new Disposable(() => { state.visible = false; send(); });
        handle.update = (patch) => { Object.assign(state, patch || {}); send(); };
        return handle;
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
      // Values come from the settings schema (`contributes.configuration`) and what the user saved.
      getConfiguration(section) {
        const full = (k) => (section ? section + '.' + k : k);
        const read = (k) => call('getConfiguration', { key: full(k) });
        return {
          get(k, d) { const v = read(k); return v === null || v === undefined ? d : v; },
          has(k) { const v = read(k); return v !== null && v !== undefined; },
          update(k, value) { call('updateConfiguration', { key: full(k), value }); return Promise.resolve(); },
        };
      },
      onDidChangeConfiguration: configEvents.event,
    },
    registry: {
      // Offers a registry on the Registries page (`{ name, url }`, `url` is the host). Disposing
      // withdraws it. Credentials are still entered by the user and kept in the keychain.
      suggestRegistry(suggestion) {
        const s = suggestion || {};
        const url = String(s.url || '');
        call('suggestRegistry', { name: String(s.name || url), url });
        return new Disposable(() => call('removeRegistrySuggestion', { url }));
      },
    },
    provider: {
      createProvider(options) {
        options = options || {};
        const id = String(options.id || options.name);
        let status = options.status || 'unknown';
        const emitter = new EventEmitter();
        call('registerProvider', { id, name: String(options.name || id), status });
        const set = (s) => { status = s; call('updateProviderStatus', { id, status: s }); emitter.fire(s); };
        const connections = [];
        return {
          id, name: options.name,
          get status() { return status; },
          updateStatus: set,
          onDidUpdateStatus: emitter.event,
          registerLifecycle(lifecycle) {
            lifecycles.set(id, lifecycle);
            call('registerLifecycle', { provider: id });
            if (typeof lifecycle.status === 'function') { try { set(lifecycle.status()); } catch (_) { /* keep the current status */ } }
            return new Disposable(() => lifecycles.delete(id));
          },
          registerContainerProviderConnection(connection) {
            const endpoint = (connection.endpoint && connection.endpoint.socketPath) || '';
            const st = typeof connection.status === 'function' ? connection.status() : 'unknown';
            call('registerConnection', { provider: id, name: String(connection.name), endpoint, status: st });
            connections.push(connection);
            return new Disposable(() => { const i = connections.indexOf(connection); if (i >= 0) connections.splice(i, 1); });
          },
          setContainerProviderConnectionFactory() { return new Disposable(() => {}); },
          dispose() { lifecycles.delete(id); call('disposeProvider', { id }); },
        };
      },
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
    execute(id, argsJson) {
      let args = [];
      try { args = JSON.parse(argsJson || '[]'); } catch (_) { /* no arguments */ }
      api.commands.executeCommand(id, ...args).then(undefined, (e) => call('commandFailed', { message: String((e && e.message) || e) }));
    },
    lifecycle(providerId, action) {
      const lc = lifecycles.get(providerId);
      if (!lc || typeof lc[action] !== 'function') { call('commandFailed', { message: 'provider ' + providerId + ' cannot ' + action }); return; }
      Promise.resolve().then(() => lc[action]()).then(undefined, (e) => call('commandFailed', { message: String((e && e.message) || e) }));
    },
    configChanged(key) {
      configEvents.fire({ key, affectsConfiguration: (section) => key === section || key.startsWith(section + '.') });
    },
  };
})
