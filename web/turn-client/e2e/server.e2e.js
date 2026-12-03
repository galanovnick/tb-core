// End-to-end tests: real TurnClient instances against the real Rust server.
//
// Builds and starts the `dev_server` example (demo game `race21`) on a free
// port, then drives it with Node's built-in WebSocket and fetch (Node 22+).
// Run with: npm run test:e2e (needs `cargo` on PATH).

import assert from 'node:assert/strict';
import { execFileSync, spawn } from 'node:child_process';
import { createServer } from 'node:net';
import { fileURLToPath } from 'node:url';
import { after, before, test } from 'node:test';

import { TurnApi, TurnClient } from '../turn-client.js';

const REPO_ROOT = fileURLToPath(new URL('../../../', import.meta.url));
const CARGO = process.env.CARGO ?? 'cargo';
const EVENT_TIMEOUT_MS = 5000;

/** @type {import('node:child_process').ChildProcess} */
let server;
let serverUrl;

function freePort() {
  return new Promise((resolve, reject) => {
    const probe = createServer();
    probe.once('error', reject);
    probe.listen(0, '127.0.0.1', () => {
      const { port } = probe.address();
      probe.close(() => resolve(port));
    });
  });
}

async function waitForHealth(url) {
  const deadline = Date.now() + 15_000;
  while (Date.now() < deadline) {
    try {
      const response = await fetch(new URL('health', `${url}/`));
      if (response.ok) return;
    } catch {
      // Server not listening yet.
    }
    await new Promise((resolve) => setTimeout(resolve, 100));
  }
  throw new Error(`dev_server did not become healthy at ${url}`);
}

before(async () => {
  execFileSync(CARGO, ['build', '--quiet', '-p', 'turn-server', '--example', 'dev_server'], {
    cwd: REPO_ROOT,
    stdio: 'inherit',
  });
  const port = await freePort();
  serverUrl = `http://127.0.0.1:${port}`;
  server = spawn(`${REPO_ROOT}target/debug/examples/dev_server`, {
    env: { ...process.env, BIND_ADDR: `127.0.0.1:${port}` },
    stdio: 'ignore',
  });
  await waitForHealth(serverUrl);
});

after(() => {
  server?.kill();
});

function memoryStorage() {
  const data = new Map();
  return {
    data,
    getItem: (key) => data.get(key) ?? null,
    setItem: (key, value) => data.set(key, value),
    removeItem: (key) => data.delete(key),
  };
}

const openClients = [];

function player(roomId, name, storage = memoryStorage()) {
  const client = new TurnClient({ serverUrl, roomId, name, storage });
  openClients.push(client);
  return client;
}

/**
 * Resolve with the detail of the next `type` event that satisfies `predicate`.
 * @returns {Promise<any>}
 */
function nextEvent(client, type, predicate = () => true) {
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      off();
      reject(new Error(`timed out waiting for "${type}" on ${client.playerId ?? 'client'}`));
    }, EVENT_TIMEOUT_MS);
    const off = client.on(type, (detail) => {
      if (!predicate(detail)) return;
      clearTimeout(timer);
      off();
      resolve(detail);
    });
  });
}

async function joinRoom(roomId, name, storage) {
  const client = player(roomId, name, storage);
  const joined = nextEvent(client, 'joined');
  client.connect();
  await joined;
  return client;
}

/** Create a race21 room with Ada (host, p1) and Bob (p2), match started. */
async function startedMatch() {
  const { room_id: roomId } = await new TurnApi(serverUrl).createRoom('race21');
  const ada = await joinRoom(roomId, 'Ada');
  const bobStorage = memoryStorage();
  const bob = await joinRoom(roomId, 'Bob', bobStorage);

  const views = [nextEvent(ada, 'state'), nextEvent(bob, 'state')];
  ada.start();
  await Promise.all(views);
  return { roomId, ada, bob, bobStorage };
}

/** Make `mover` add `amount` and wait until `watcher` sees the new total. */
async function play(mover, watcher, amount) {
  const total = (mover.view?.total ?? 0) + amount;
  const seen = nextEvent(watcher, 'state', (view) => view.total === total);
  mover.act({ add: amount });
  await seen;
}

after(() => {
  for (const client of openClients) client.close();
});

test('lists games and rejects unknown ones over HTTP', async () => {
  const api = new TurnApi(serverUrl);
  assert.deepEqual(await api.listGames(), [
    { id: 'race21', min_players: 2, max_players: 4, default_settings: null },
  ]);
  await assert.rejects(api.createRoom('race21', { unexpected: true }), {
    name: 'TurnApiError',
    status: 400,
  });
  await assert.rejects(api.createRoom('chess'), { name: 'TurnApiError', status: 400 });
});

test('full match: roster, host, views, rejection, and win', async () => {
  const { ada, bob } = await startedMatch();

  assert.equal(ada.isHost, true);
  assert.equal(bob.isHost, false);
  assert.equal(ada.gameId, 'race21');
  assert.equal(ada.settings, null);
  assert.ok(Math.abs(ada.serverNow() - Date.now()) < 1_000);
  assert.deepEqual(bob.players.map((p) => p.name), ['Ada', 'Bob']);
  assert.equal(ada.view.your_turn, true);
  assert.equal(bob.view.your_turn, false);

  const rejected = nextEvent(bob, 'rejected');
  bob.act({ add: 1 });
  assert.deepEqual(await rejected, { reason: 'Not your turn' });

  // Alternate adding 3 until Ada reaches exactly 21.
  for (let turn = 0; turn < 6; turn += 1) {
    const [mover, watcher] = turn % 2 === 0 ? [ada, bob] : [bob, ada];
    await play(mover, watcher, 3);
  }
  const endings = [nextEvent(ada, 'ended'), nextEvent(bob, 'ended')];
  ada.act({ add: 3 });
  for (const outcome of await Promise.all(endings)) {
    assert.deepEqual(outcome, { type: 'Winner', data: 'p1' });
  }
});

test('a new client with the same storage reclaims the seat and state', async () => {
  const { roomId, ada, bob, bobStorage } = await startedMatch();
  await play(ada, bob, 2);
  bob.close();

  const bobAgain = await joinRoom(roomId, 'Bob', bobStorage);
  assert.equal(bobAgain.playerId, 'p2');
  const view = bobAgain.view ?? (await nextEvent(bobAgain, 'state'));
  assert.equal(view.total, 2);
  assert.equal(view.your_turn, true);
});

test('leaving mid-match forfeits and the opponent wins', async () => {
  const { ada, bob } = await startedMatch();
  const ended = nextEvent(ada, 'ended');
  const bobClosed = nextEvent(bob, 'closed');
  bob.leave();

  assert.deepEqual(await bobClosed, { reason: 'left' });
  assert.equal(bob.hasSeat, false);
  assert.deepEqual(await ended, { type: 'Winner', data: 'p1' });
  assert.equal(ada.players[1].forfeited, true);
});

test('host kicks from the lobby and the kicked seat cannot rejoin', async () => {
  const { room_id: roomId } = await new TurnApi(serverUrl).createRoom('race21');
  const ada = await joinRoom(roomId, 'Ada');
  const bobStorage = memoryStorage();
  const bob = await joinRoom(roomId, 'Bob', bobStorage);

  // Keep a copy of Bob's stored token to try it again after the kick.
  const savedSeat = [...bobStorage.data];
  assert.equal(savedSeat.length, 1, 'Bob should have a stored token');

  const kicked = nextEvent(bob, 'closed');
  const roster = nextEvent(ada, 'players', (players) => players.length === 1);
  ada.kick('p2');
  assert.deepEqual(await kicked, { reason: 'kicked' });
  await roster;

  assert.equal(bob.hasSeat, false);
  for (const [key, value] of savedSeat) bobStorage.setItem(key, value);
  const bobAgain = player(roomId, 'Bob', bobStorage);
  const refused = nextEvent(bobAgain, 'closed');
  bobAgain.connect();
  assert.deepEqual(await refused, { reason: 'join-failed', message: 'Invalid player token' });
  assert.equal(bobAgain.hasSeat, false);
});

test('invalid names and full rooms are refused joins', async () => {
  const { room_id: roomId } = await new TurnApi(serverUrl).createRoom('race21');

  const longName = player(roomId, 'x'.repeat(25));
  const refused = nextEvent(longName, 'closed');
  longName.connect();
  assert.deepEqual(await refused, {
    reason: 'join-failed',
    message: 'Name must be 1-24 characters',
  });

  // race21 seats four; the fourth join auto-starts, the fifth is refused.
  for (const name of ['A', 'B', 'C', 'D']) await joinRoom(roomId, name);
  const late = player(roomId, 'E');
  const lateClosed = nextEvent(late, 'closed');
  late.connect();
  assert.deepEqual(await lateClosed, { reason: 'join-failed', message: 'Game already started' });
});
