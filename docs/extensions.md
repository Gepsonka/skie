# Skie extensions

Skie runs Podman Desktop-style JavaScript extensions in an embedded QuickJS engine
(crate `skie-extensions`). Each extension gets its own isolated JS context on a dedicated host thread.

## Installing

Put an extension folder under `~/.skie/extensions/` (override with `SKIE_EXTENSIONS_DIR`) and press
**Reload extensions** on the Extensions page. A folder is an extension when it has a `package.json`:

```json
{
  "name": "hello",
  "publisher": "skie",
  "displayName": "Hello Extension",
  "version": "0.1.0",
  "main": "./extension.js",
  "contributes": { "commands": [{ "command": "hello.say", "title": "Hello: Say hello" }] }
}
```

`main` is a CommonJS file exporting `activate(context)` and optionally `deactivate()`.
See `crates/skie-extensions/tests/fixtures/hello` for a working example.

## API (subset of `@podman-desktop/api`)

| Namespace | Available |
| --- | --- |
| `commands` | `registerCommand`, `executeCommand`, `getCommands` |
| `window` | `showInformationMessage`, `showWarningMessage`, `showErrorMessage` (shown as toasts), `createStatusBarItem` (`text`, `show`, `hide`, `dispose`; shown in the sidebar footer) |
| `containerEngine` | `listContainers`, `listImages`, `listPods`, `listVolumes`, `listNetworks`, `startContainer`, `stopContainer`, `restartContainer`, `deleteContainer`, `pullImage` |
| `env` | `isMac`, `isLinux`, `isWindows`, `openExternal` |
| `configuration` | `getConfiguration().get(key, default)` (returns defaults; persistence not implemented) |
| top level | `Disposable`, `EventEmitter`, `version` |

`require()` resolves `@podman-desktop/api` and a minimal `path`. Any other module (`fs`, `child_process`, …)
throws, and the extension is shown as **Failed** with the error. Extensions activate eagerly on load
(`activationEvents` is ignored). Async functions and promises work; the host pumps the job queue.

## Not yet supported

Providers (`provider.createProvider`, registry/auth providers), tray menus, webviews/Svelte UI contributions,
`contributes.configuration` / `menus` / `views`, Node built-ins, installing from an OCI image or the
Podman Desktop catalog, and per-extension enable/disable. WASM extensions are planned as a second kind
(see PLAN.md).
