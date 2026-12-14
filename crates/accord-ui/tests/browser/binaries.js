'use strict';

const path = require('node:path');

// Keep the four suites on the same Cargo profile, including when npm runs
// from the browser directory. A misspelled profile must never test debug.
const root = path.resolve(__dirname, '../../../..');
const profile = process.env.ACCORD_TEST_PROFILE ?? 'debug';
if (!['debug', 'release'].includes(profile)) {
  throw new Error('ACCORD_TEST_PROFILE must be debug or release');
}
const binDir = path.resolve(process.env.CARGO_TARGET_DIR || path.join(root, 'target'), profile);
module.exports = { root, binDir };
