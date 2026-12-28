# Skie extensions

Skie runs two kinds of extensions side by side, both described by a Podman Desktop-style `package.json`:

| Kind | Entry | Runs in | Crate |
| --- | --- | --- | --- |
| JavaScript | `"main": "./extension.js"` | QuickJS, one isolated context per extension | `skie-extensions` |
| WASM | `"wasm": "./extension.wasm"` | wasmtime (component model), one store per extension | `skie-wasm` |

A manifest declares exactly one of `main` and `wasm`. Every extension is activated eagerly on load
(`activationEvents` is ignored), on a dedicated host thread, so a slow extension never blocks the UI.
JS and WASM extensions use the same native bridge, so they see the same commands, window, engine,
configuration and provider APIs.

## Installing, enabling, uninstalling

Open the **Extensions** page:

- **Install from folder…** copies a folder (with a `package.json`) into the extensions directory
  (`~/.skie/extensions/`, override with `SKIE_EXTENSIONS_DIR`) and activates it. Installing the same
  id again upgrades it in place. Symlinks and `.git` are not copied.
- **Install from image** pulls an OCI image through the Podman engine, exports it (`podman save`
  semantics, `docker-archive`; `oci-archive` with gzip layers also works) and unpacks the `/extension`
  tree of every layer, in order, honouring whiteouts, into the extensions directory. This is the same
  layout Podman Desktop extension images use (`/extension/package.json` + files). Layers may be gzip,
  zstd (decoded in pure Rust, capped like gzip) or uncompressed. The engine must be running to install
  from an image. An image you built yourself (`podman build -t localhost/my-extension …`) is not pulled:
  install it as `localhost/my-extension`.
- **Disable / Enable** deactivates or reactivates an extension and remembers the choice.
- **Uninstall** (asks to confirm) deactivates the extension and deletes its folder. Its settings are
  kept, for when it is installed again.
- Dropping a folder into the extensions directory and pressing **Reload** still works.

Persisted state (disabled extensions and configuration values) lives in
`<extensions dir>/.skie-state.json`.

## Manifest

```json
{
  "name": "hello",
  "publisher": "skie",
  "displayName": "Hello Extension",
  "version": "0.1.0",
  "main": "./extension.js",
  "contributes": {
    "commands": [{ "command": "hello.say", "title": "Hello: Say hello" }],
    "menus": {
      "dashboard/container": [{ "command": "hello.say", "title": "Say hello" }],
      "dashboard/image": [{ "command": "hello.say" }]
    },
    "configuration": {
      "title": "Hello",
      "properties": {
        "hello.greeting": { "type": "string", "default": "Hi", "description": "What to say" }
      }
    }
  }
}
```

### `contributes.configuration`

One section object or an array of them, as in Podman Desktop. Each property supports `type`
(`string`, `number`, `integer`, `boolean`), `default`, `description`/`markdownDescription`, `enum`,
`minimum`, `maximum` and `hidden`. The Extensions page shows a **Settings** block per active
extension: a toggle for booleans, buttons for enums, text inputs for strings and numbers (saved on
Enter or when the field loses focus), and **Reset** for values that differ from the default. Values
are validated against the schema, persisted, and read by extensions through
`configuration.getConfiguration(section).get(key, default)`. Extensions are told about changes via
`configuration.onDidChangeConfiguration`.

### `contributes.menus`

Entries for `dashboard/container` appear as extra buttons on every container row and on the
container details page; entries for `dashboard/image` appear on every image row. The command is run
with the container or image (the engine's JSON object) as its first argument. `title` overrides the
command's own title. Entries whose command the extension never registered are hidden.

An entry can carry a `when` clause, evaluated for each row, to show it only where it applies:

```json
"dashboard/container": [
  { "command": "acme.shell", "title": "Open shell", "when": "containerState == 'running'" },
  { "command": "acme.logs", "when": "containerLabel.acme.managed == 'true' && !isWindows" }
]
```

A clause is a boolean expression: `'text'` / `"text"`, number, `true` and `false` literals; context
keys; `==`, `!=`, `<`, `<=`, `>`, `>=`; `!`, `&&`, `||` (loosest) and parentheses. A key that is not
in the context is undefined: falsy, equal to nothing, so `missing != 'x'` holds. A bare value is
truthy when it is `true`, a non-empty string or a non-zero number. A clause that does not parse
hides its entry (the reason is on `ExtensionInfo::menus`).

Context keys for every menu: `os` (`windows`, `macos`, `linux`), `isWindows`, `isMac`, `isLinux`.

| Menu | Keys |
| --- | --- |
| `dashboard/container` | `containerName`, `containerImage`, `containerState` (`running`, `paused`, `created`, `exited` or `other`), `containerRunning`, `containerPod`, `containerLabel.<label name>` |
| `dashboard/image` | `imageName`, `imageId`, `imageSize` (bytes), `imageInUse`, `imageDangling` |

### Status area

`window.createStatusBarItem()` items are shown in the sidebar footer. Set `item.command` to make an
item clickable, and `item.tooltip` for hover text. The footer is always available; for the system
tray, see below.

### Tray menu items

`tray.registerMenuItem({ id, label, enabled?, checked?, visible?, command? })` adds an entry to the
system tray menu, between the Podman machine toggles and **Quit Skie**, ordered by extension and then
`id`. Clicking it runs `command` (default: the item's `id`) from the same extension. Setting
`checked` to `true` or `false` makes it a check item. Registering an `id` again replaces the entry.
The call returns a disposable with `update({ label, enabled, checked, visible, command })` to change
the entry later and `dispose()` to remove it. A disabled item cannot be clicked, and an extension's
items disappear when it is disabled, uninstalled or reloaded.

```js
const toggle = api.tray.registerMenuItem({ id: 'proxy', label: 'Use proxy', checked: false });
api.commands.registerCommand('proxy', () => {
  toggle.update({ checked: !state.on });
});
```

Tray items are not available to WASM guests yet.

### Providers on the Dashboard

Providers created by extensions appear in a **Providers** card on the Dashboard with their status,
their container connections and, when the extension registered a lifecycle, Start/Stop buttons.

### Suggested registries

`registry.suggestRegistry({ name, url })` offers a registry on the **Registries** page (Credentials
tab, "Suggested by extensions"); clicking it fills the *Registry* field so the user only adds a
username and password. `url` is the registry host (`ghcr.io`, `registry.example.com:5000`), not a
URL with a scheme; a bad value throws. Calling it again with the same host replaces the entry, the
returned disposable withdraws it, and deactivating the extension removes everything it suggested.
Suggested registries contain no credentials. Manually entered credentials stay in the system
keychain. Extensions that explicitly implement the credential-provider API below receive their own
registry credentials through that API. WASM suggestion guests call `suggest-registry(name, url)` /
`remove-registry-suggestion(url)`.

### Authentication sessions

An extension can provide accounts and sessions, or consume sessions from another extension:

```js
const provider = api.authentication.registerAuthenticationProvider(
  'acme',
  'Acme',
  {
    async getSessions(scopes) { return [session]; },
    async createSession(scopes) { return session; },
    async removeSession(id) { /* sign out */ },
  },
);
const session = await api.authentication.getSession('acme', ['read'], { createIfNone: true });
```

`getSession` supports `createIfNone`, `forceNewSession`, `silent` and `clearSessionPreference`.
`silent` returns no session instead of creating one. `clearSessionPreference` is accepted for API
compatibility but has no effect because Skie does not yet have an account-picker preference store.
`createSession(id, scopes)` explicitly creates a session. Providers can fire
`onDidChangeSessions`; consumers subscribe with `authentication.onDidChangeSessions`. Registrations
are owned by their extension and are removed on disable, uninstall or reload.

The Extensions page lists every account under the extension that provides it, in both apps. Skie reads
them with `getSessions()` (without scopes; with `[]` if that throws) when the provider registers and
whenever it fires `onDidChangeSessions`. An account that has no `account.label` goes by its id.

- **Signing in.** When `getSession` finds no session and is neither `silent` nor told to create one, it
  returns `undefined` and the page offers to sign in for that extension. That calls `createSession`
  with the scopes asked for. Fire `onDidChangeSessions` when the session exists, so that the extension
  that waits can ask again. `createSession` may take as long as it needs.
- **Signing out** calls `removeSession(id)`. A provider without it, and any WASM component, keeps its
  sessions: the page then only lists them.

Access tokens never reach the page. Skie keeps the session's id, the account's label and the scopes.

### Registry credential providers

`registry.registerRegistry({ source, serverUrl, username, secret })` publishes a registry and
returns a disposable. Registrations with the same source, server URL and username replace an
existing registration owned by the same extension, and fire register, update and unregister events.
A registry provider implements `registry.registerRegistryProvider({ name, create(options) })`.
The Registries page then offers `name` as a place to keep a new login; `create` gets
`{ serverUrl, username, secret }`, checks and stores them, and returns the registry (throw an
`Error` to refuse, its message is shown).

Published registries are listed on the Registries page next to the ones in the system keychain.
Skie uses them to pull, push and search on the matching server, unless the user saved a login of
their own for it. They last as long as the extension runs, so register them again in `activate`.

Credential values are passed to the provider and to registry event subscribers. They are not
included in `ExtensionInfo`, extension-list debug output or host-generated log messages. Extensions
must avoid logging credentials themselves.

### Image checkers

An extension can look for problems in an image. The page of an image then has a **Checks** tab, in
both apps:

```js
const checker = api.imageChecker.registerImageCheckerProvider({
  async check(image, token) {
    const { Config } = await api.containerEngine.getImageInspect(image.engineId, image.Id);
    return {
      checks: [{
        name: 'Has a user',
        status: Config.User ? 'success' : 'failed',
        severity: 'high', // 'low', 'medium', 'high' or 'critical'; only for what failed
        markdownDescription: 'Add a `USER` to the Containerfile.',
      }],
    };
  },
}, { label: 'Acme Scanner' }); // without a label it goes by the extension's name
context.subscriptions.push(checker);
```

`image` is an entry of `listImages()`, with `engineId`, `engineName`, `engineType` and `isManifest`
added. Skie calls `check` when the user opens the tab or asks to check again, one checker after the
other, and shows what failed first. Throw an `Error` if the image cannot be checked. A check must
finish without waiting for the user; `token` is there for compatibility, as Skie cancels nothing.
Descriptions are shown as plain text. WASM components cannot check images yet.

## JavaScript API (subset of `@podman-desktop/api`)

| Namespace | Available |
| --- | --- |
| `commands` | `registerCommand`, `executeCommand`, `getCommands` |
| `window` | `showInformationMessage`, `showWarningMessage`, `showErrorMessage` (toasts), `createStatusBarItem` (`text`, `tooltip`, `command`, `show`, `hide`, `dispose`) |
| `containerEngine` | `listContainers`, `listImages`, `listPods`, `listVolumes`, `listNetworks`, `startContainer`, `stopContainer`, `restartContainer`, `deleteContainer`, `pullImage`, `getImageInspect` |
| `provider` | `createProvider({ id, name, status })` returning `{ status, updateStatus, onDidUpdateStatus, registerLifecycle({ start, stop, status? }), registerContainerProviderConnection({ name, status(), endpoint: { socketPath } }), setContainerProviderConnectionFactory, dispose }` |
| `configuration` | `getConfiguration(section?)` with `get(key, default)`, `has`, `update`; `onDidChangeConfiguration` (events have `affectsConfiguration(section)`) |
| `registry` | `suggestRegistry({ name, url })`; `registerRegistry`, `unregisterRegistry`, `registerRegistryProvider`; `onDidRegisterRegistry`, `onDidUpdateRegistry`, `onDidUnregisterRegistry` |
| `authentication` | `getSession`, `createSession`, `registerAuthenticationProvider`, `onDidChangeSessions` |
| `imageChecker` | `registerImageCheckerProvider` |
| `tray` | `registerMenuItem({ id, label, enabled?, checked?, visible?, command? })` returning a disposable with `update(patch)` |
| `env` | `isMac`, `isLinux`, `isWindows`, `openExternal` |
| top level | `Disposable`, `EventEmitter`, `version` |

Provider statuses are the Podman Desktop ones: `not-installed`, `installed`, `configured`, `ready`,
`starting`, `started`, `stopping`, `stopped`, `error`, `unknown`.

`require()` resolves `@podman-desktop/api` and a minimal `path`. Any other module (`fs`,
`child_process`, …) throws and the extension is shown as **Failed** with the error. Async functions
and promises work; the host pumps the job queue. See `crates/skie-extensions/tests/fixtures/hello`.

## WASM extensions

A WASM extension is a WebAssembly *component* implementing the `extension` world in
[`crates/skie-wasm/wit/extension.wit`](../crates/skie-wasm/wit/extension.wit):

- **imports** `host` (log, show-message, register-command, set-status-item, set-tray-item, open-external,
  get-configuration, register-provider, update-provider-status, register-connection,
  register-lifecycle, dispose-provider) and `engine` (list-containers/images/pods/volumes/networks,
  start/stop/restart/delete-container, pull-image; list calls return the engine's JSON);
- **exports** `activate`, `deactivate`, `execute-command(id, args-json)` and
  `provider-lifecycle(provider-id, action)` and `configuration-changed(key)` (called after the user,
  or any extension, changes a configuration key; read the new value with `get-configuration`).
  `set-tray-item` is `tray.registerMenuItem` for guests: a record with `id`, `label`, `enabled`,
  `checked` (none = plain item), `command` (empty = the id) and `visible` (false removes it).
  The WIT package is `skie:extension@0.2.0`; guests built against 0.1.0 must add the new export.

Manifest: `"wasm": "./extension.wasm"` instead of `"main"`; `contributes` works exactly as for JS.
Commands declared in `contributes.commands` are registered by calling `register-command` from
`activate`.

Sandboxing: guests get no files, sockets, environment or inherited stdio (a minimal WASI context is
linked so Rust `std` guests built for `wasm32-wasip2` load). Each call into a guest has a fuel budget
(500 million wasm instructions, a few seconds at worst) and the linear memory is capped at 256 MiB, so a runaway or leaky
extension traps instead of hanging Skie.

### Building the sample

`crates/skie-wasm/tests/fixtures/hello-wasm` is a Rust guest using
[`wit-bindgen`](https://crates.io/crates/wit-bindgen). It is its own workspace (excluded from the
main one). The built `hello.wasm` (about 57 KB) is committed so tests need no wasm toolchain:

```bash
rustup target add wasm32-wasip2
cd crates/skie-wasm/tests/fixtures/hello-wasm
cargo build --release --target wasm32-wasip2
cp target/wasm32-wasip2/release/hello_wasm.wasm hello.wasm
```

Any language with component-model tooling works (`cargo component`, `jco componentize`,
`wasm-tools component new`); only the WIT contract matters. To try the sample in the app, install the
`hello-wasm` folder (it needs `package.json` and `hello.wasm`; skip `target/`).

### WASM credential services

Components that need authentication or registry credential services implement the opt-in
`skie:extension-services/extension@0.3.0` world in
[`crates/skie-wasm/wit-services/extension.wit`](../crates/skie-wasm/wit-services/extension.wit).
The original `skie:extension@0.2.0` world is unchanged and existing components still load.

The services interface uses JSON values at the ABI boundary. A consumer calls `request-session`
and receives the result through its `complete-request` export. An authentication provider receives
`authentication-request` and answers with the `complete-request` import. A registry provider returns
registry JSON from `registry-create`. Registry and authentication events have corresponding exports.
The services fixture at `crates/skie-wasm/tests/fixtures/services-wasm` demonstrates the complete
flow, including a component that provides and consumes its own session service.

Not yet available to WASM guests: `contributes.menus` arguments beyond the JSON array passed to
`execute-command`.

## Not yet supported

Kube providers, webviews/Svelte UI contributions, `contributes.views`, Node built-ins and the Podman
Desktop catalog.
