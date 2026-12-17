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
  console.log('hello activated');
}

function deactivate() {}

module.exports = { activate, deactivate };
