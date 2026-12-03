import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

const home = fs.mkdtempSync(path.join(os.tmpdir(), 'bridge-test-home-'));
Object.assign(process.env, {
  HOME: home, USERPROFILE: home, WF_HOME: path.join(home, '.wf'),
  APPDATA: path.join(home, 'AppData', 'Roaming'), LOCALAPPDATA: path.join(home, 'AppData', 'Local'),
  ProgramData: path.join(home, 'ProgramData'),
});
export const testDocuments = () => path.join(home, 'Documents');
process.on('exit', () => fs.rmSync(home, { recursive: true, force: true }));
