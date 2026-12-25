// This entry is bundled into the trusted Web client. The installation supplies
// only the opaque realm and its Worker inputs. Python stays behind the pinned handle.
import { BrowserHost } from '../browser/supervisor.mjs';
import { openInstallation } from './installation.mjs';
import { OpfsWorkspaceStore } from './opfs.mjs';

export async function prepareBrowserHost(options, signal) {
  if (typeof options.transport !== 'function') throw Error('Browser Host requires the Web HTTP transport');
  const handle = await openInstallation(options.manifestUrl, signal);
  const light = await handle.light(signal);
  signal?.throwIfAborted();
  // A participant needs a descriptor and lease token, never a physical writer.
  return new BrowserHost(null, { handle, light, openWorkspace: () => OpfsWorkspaceStore.open(options) }, options);
}

export async function openBrowserHost(options, signal) {
  const host = await prepareBrowserHost(options, signal);
  try {
    await host.activate();
    signal?.throwIfAborted();
    return host;
  } catch (error) {
    await host.close();
    throw error;
  }
}
