// Loaded before every test file, and inherited by every tango the tests spawn: the suite never
// reaches the network for the remote presets file. remote-presets.test.ts turns it back on,
// against its own stand-in for tknet.ai.
process.env.TANGO_PRESETS ??= 'off';
