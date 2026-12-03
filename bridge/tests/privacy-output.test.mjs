import './test-home.mjs';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { info, Jobs, resolveProject } from '../src/jobs.mjs';
import { workerSettings } from '../src/worker-settings.mjs';
import { displayHomePaths } from '../src/paths.mjs';

test('pipeline_info and worker_settings hide the profile in structured data and text', () => {
  const profile = os.homedir();
  assert.equal(profile, process.env.USERPROFILE);
  const home = path.join(profile, '.wf');
  const state = path.join(home, 'state', 'bridge');
  const root = path.join(profile, 'projects');
  const project = path.join(root, 'example');
  const config = { projects: { example: project }, allowedRoots: [root] };
  fs.mkdirSync(path.join(home, 'panel'), { recursive: true });
  fs.writeFileSync(path.join(home, 'panel', 'preset.json'), JSON.stringify({ name: project }));
  const metadata = info(config, state, 'default');
  const settings = workerSettings(home, state, 'default', config);
  const displayed = path.join('~', 'projects', 'example');
  assert.deepEqual(metadata.projects, { example: displayed });
  assert.deepEqual(metadata.allowed_roots, [path.join('~', 'projects')]);
  assert.equal(metadata.state_directory, path.join('~', '.wf', 'state', 'bridge'));
  assert.equal(settings.active_preset, displayed);
  assert.ok(settings.text.includes(displayed));
  for (const result of [settings, metadata]) {
    const wire = JSON.stringify(result).toLowerCase();
    assert.ok(!wire.includes(JSON.stringify(process.env.USERPROFILE).slice(1, -1).toLowerCase()));
  }
  assert.equal(displayHomePaths(profile), '~');
  for (const suffix of ['.', ':', ']', '}', '>', '-other', 'x']) {
    assert.equal(displayHomePaths(profile.toUpperCase().replace(/[\\/]/g, '/') + suffix), '~' + suffix);
    assert.equal(displayHomePaths(profile.toLowerCase().replace(/[\\/]/g, '\\') + suffix), '~' + suffix);
  }
  fs.mkdirSync(project, { recursive: true });
  for (const input of [displayed, '~/projects/example', '~\\projects\\example']) {
    assert.equal(resolveProject(config, input), fs.realpathSync.native(project));
  }
  assert.throws(() => resolveProject(config, '~/projects/..'), /outside allowedRoots/);
  assert.equal(config.projects.example, project);
  assert.deepEqual(config.allowedRoots, [root]);
  assert.equal(Jobs.prototype.view.call(null, { task: { project } }).project, project);
});
