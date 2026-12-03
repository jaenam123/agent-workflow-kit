// Stdio integration clients launch the real server in a separate Node process.
// Supply its fixture Known Folder without reading the account's registry.
import childProcess from 'node:child_process';
import { syncBuiltinESMExports } from 'node:module';
import path from 'node:path';

const exec = childProcess.execFileSync;
childProcess.execFileSync = (program, args, options) => {
  if (path.basename(program).toLowerCase() === 'reg.exe')
    return '    Personal    REG_EXPAND_SZ    %USERPROFILE%\\Documents';
  return exec(program, args, options);
};
syncBuiltinESMExports();
