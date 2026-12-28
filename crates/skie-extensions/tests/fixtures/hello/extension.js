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
  // Someone to sign in as, and a command that wants to know who that is. A real provider would ask
  // its service, and keep the session.
  let sessions = [];
  const changes = new extensionApi.EventEmitter();
  context.subscriptions.push(
    extensionApi.authentication.registerAuthenticationProvider('hello.accounts', 'Hello Accounts', {
      onDidChangeSessions: changes.event,
      async getSessions(scopes) {
        return sessions.filter((session) => !scopes || String(session.scopes) === String(scopes));
      },
      async createSession(scopes) {
        const session = { id: 'hello-1', accessToken: 'hello-token', account: { id: 'ada', label: 'Ada' }, scopes };
        sessions = [session];
        changes.fire({ added: [session], removed: [], changed: [] });
        return session;
      },
      async removeSession(id) {
        const removed = sessions.filter((session) => session.id === id);
        sessions = sessions.filter((session) => session.id !== id);
        changes.fire({ added: [], removed, changed: [] });
      },
    }),
    extensionApi.commands.registerCommand('hello.whoami', async () => {
      const session = await extensionApi.authentication.getSession('hello.accounts', ['profile']);
      extensionApi.window.showInformationMessage(
        session ? 'You are ' + session.account.label : 'Sign in on the Extensions page first',
      );
    }),
  );
  // Something to say about an image. A real checker would look at what is in it.
  context.subscriptions.push(
    extensionApi.imageChecker.registerImageCheckerProvider({
      async check(image) {
        const { Config } = await extensionApi.containerEngine.getImageInspect(image.engineId, image.Id);
        const user = (Config && Config.User) || 'root';
        const root = ['root', '0'].includes(user.split(':')[0]);
        const tags = image.RepoTags || [];
        return {
          checks: [
            { name: 'Has a name', status: tags.length > 0 ? 'success' : 'failed', severity: 'low' },
            {
              name: root ? 'Runs as root' : 'Runs as an ordinary user',
              status: root ? 'failed' : 'success',
              severity: 'high',
              markdownDescription: root ? 'Add a USER to the Containerfile, so a break-in cannot do as much.' : 'As ' + user + '.',
            },
          ],
        };
      },
    }, { label: 'Hello Checks' }),
  );
  console.log('hello activated');
}

function deactivate() {}

module.exports = { activate, deactivate };
