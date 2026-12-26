const extensionApi = require('@podman-desktop/api');

async function activate(context) {
  context.subscriptions.push(
    extensionApi.commands.registerCommand('hello.say', () => {
      extensionApi.window.showInformationMessage('Hello from the extension!');
    }),
    extensionApi.commands.registerCommand('hello.count', async () => {
      const containers = await extensionApi.containerEngine.listContainers();
      extensionApi.window.showInformationMessage('You have ' + containers.length + ' containers');
    }),
  );
  // A system tray entry that runs the same command.
  context.subscriptions.push(
    extensionApi.tray.registerMenuItem({ id: 'say', label: 'Say hello', command: 'hello.say' }),
  );
  // A registry for the Registries page.
  context.subscriptions.push(
    extensionApi.registry.suggestRegistry({ name: 'Hello Registry', url: 'registry.hello.example:5000' }),
  );
  // Something else than the keychain to keep a registry login in. A real one would store it.
  context.subscriptions.push(
    extensionApi.registry.registerRegistryProvider({
      name: 'Hello Vault',
      async create({ serverUrl, username, secret }) {
        if (secret === 'wrong') throw new Error('the registry refused the password');
        return { source: 'Hello Vault', serverUrl, username, secret };
      },
    }),
  );
  console.log('hello activated');
}

function deactivate() {}

module.exports = { activate, deactivate };
