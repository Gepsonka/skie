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
  console.log('hello activated');
}

function deactivate() {}

module.exports = { activate, deactivate };
