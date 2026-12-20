import assert from 'node:assert/strict';
import test from 'node:test';
import { audioStatusText, blockedPeerHash, checkSentence, liveAudioRestartNote, localOnlyReason, peerStatusText, uploadStatus } from './copy.ts';
import { unquarantineHash } from '../lib/ipc.ts';

test('the audio restart note only appears for a pending change in a live session', () => {
  const note = 'Some sounds will switch after you restart Deadlock.';
  for (const state of ['running', 'in_hideout', 'in_match']) {
    assert.equal(liveAudioRestartNote({ state, audioRestartPending: true }), note);
    assert.equal(liveAudioRestartNote({ state, audioRestartPending: false }), null);
    assert.equal(liveAudioRestartNote({ state }), null);
  }
  assert.equal(liveAudioRestartNote({ state: 'ready', audioRestartPending: true }), null);
  assert.equal(liveAudioRestartNote(null), null);
});

test('match rows explain delayed skins and independent audio failures', () => {
  for (const [status, text] of [
    ['Waiting', 'Picking hero'], ['No mod', 'No mod'], ['Loaded', 'Synced'],
    ['Downloading', 'Downloading'], ['Verifying', 'Checking'], ['Loaded (partial)', 'Partly loaded'],
    ['Static Mode (Needs WinFsp)', 'Needs WinFsp'], ['Blocked: Oversized', 'Too large to share'],
    ['Blocked: Crash Quarantine', 'Blocked after two crashes'], ['unknown_code', 'Unavailable'],
  ]) {
    assert.equal(peerStatusText({ status }, false), text);
  }
  assert.equal(peerStatusText({ status: 'Vanilla fallback', missedWindow: true }, false), 'Ready next match');
  assert.equal(audioStatusText({ status: 'Loaded', audioStatus: 'Blocked: Hash Mismatch' }), 'File did not match');
  assert.equal(audioStatusText({ status: 'Loaded', audioStatus: 'Cached audio unavailable' }), 'Saved audio unavailable');
  assert.equal(audioStatusText({ status: 'Loaded', audioStatus: 'unknown_code' }), 'Unavailable');
  assert.match(localOnlyReason({ localOnly: true, safetyReason: 'bundle size 180000000 bytes exceeds 167772160 byte limit' }, 'skin'), /sharing limit/);
});

test('uploads show progress, a retry action on failure and a reason when retry must wait', () => {
  const hero = () => 'Rem';
  const failure = (reason) => uploadStatus({ active: false, label: `Sync failed for familiar — ${reason}` }, hero);
  assert.equal(uploadStatus({ active: true, label: 'Uploading Moon (2/5)' }, hero).summary, 'Uploading Moon (2/5)');
  assert.equal(uploadStatus({ active: true, completed: 2, total: 4 }, hero).summary, 'Syncing 2/4');
  assert.equal(uploadStatus({ active: false, label: 'Done' }, hero), null);
  assert.equal(failure('Upload failed. Retry sync.').retry, true);
  assert.equal(failure('Upload rate limited. Retry later.').retry, false);
  assert.equal(failure('Upload rate limited. Retry later.').summary, 'Rem · Too many uploads. Try later.');
  assert.equal(failure('Layer exceeds 160 MiB.').summary, 'Rem · Too large to share');
  assert.equal(failure('Blocked by the server.').summary, 'Rem · Server blocked upload');
});

test('Allow again checks the matching block before sending the desktop command', async (t) => {
  const skin = 'a'.repeat(64);
  const audio = 'b'.repeat(64);
  const blocked = 'Blocked: Crash Quarantine';
  const peer = { status: 'Loaded', sliceSha256: skin, audioLayerHash: audio, audioStatus: blocked };
  assert.equal(blockedPeerHash(peer, [skin]), null);
  assert.equal(blockedPeerHash(peer, [audio]), audio);
  assert.equal(blockedPeerHash({ ...peer, status: blocked }, [skin, audio]), skin);
  assert.equal(blockedPeerHash({ ...peer, audioStatus: 'Loaded' }, [audio]), null);
  assert.match(checkSentence({ fixAction: 'clear_quarantine' }), /two crashes/);
  const invoke = t.mock.fn(async () => ({ quarantinedHashes: [] }));
  globalThis.window = { __TAURI_INTERNALS__: { invoke } };
  t.after(() => { delete globalThis.window; });
  await assert.rejects(unquarantineHash(skin, [audio]));
  await assert.rejects(unquarantineHash('bad', ['bad']));
  assert.equal(invoke.mock.callCount(), 0);
  const next = await unquarantineHash(audio, [audio]);
  assert.deepEqual(invoke.mock.calls[0].arguments.slice(0, 2), ['unquarantine_hash', { hash: audio }]);
  assert.equal(blockedPeerHash(peer, next.quarantinedHashes), null);
});
