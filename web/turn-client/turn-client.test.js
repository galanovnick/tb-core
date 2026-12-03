// Unit tests for turn-client.js using only Node's built-in test runner.
// Run with: node --test (from this directory).

import assert from 'node:assert/strict';
import { afterEach, test } from 'node:test';

import { TurnApi, TurnApiError, TurnClient, webSocketUrl } from './turn-client.js';

/** In-memory stand-in for the browser WebSocket, driven by the tests. */
class FakeWebSocket {
  /** @type {FakeWebSocket[]} */
  static instances = [];

  constructor(url) {
    this.url = url;
    this.readyState = 0;
    this.sent = [];
    FakeWebSocket.instances.push(this);
  }

  static last() {
    return FakeWebSocket.instances.at(-1);
  }

  send(data) {
    this.sent.push(JSON.parse(data));
  }

  close() {
    this.readyState = 3;
  }

  serverOpen() {
    this.readyState = 1;
    this.onopen?.();
  }

  serverSend(message) {
    this.onmessage?.({ data: JSON.stringify(message) });
  }

  serverClose() {
    this.readyState = 3;
    this.onclose?.();
  }
}

function memoryStorage() {
  const data = new Map();
  return {
    data,
    getItem: (key) => data.get(key) ?? null,
    setItem: (key, value) => data.set(key, value),
    removeItem: (key) => data.delete(key),
  };
}

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

async function waitFor(predicate, timeoutMs = 1000) {
  const deadline = Date.now() + timeoutMs;
  while (!predicate()) {
    if (Date.now() > deadline) throw new Error('condition not met in time');
    await sleep(2);
  }
}

const clients = [];

function makeClient(overrides = {}) {
  const client = new TurnClient({
    roomId: 'ROOM42',
    serverUrl: 'https://game.example/api',
    name: 'Ada',
    storage: memoryStorage(),
    WebSocket: FakeWebSocket,
    reconnectMinMs: 5,
    reconnectMaxMs: 20,
    ...overrides,
  });
  clients.push(client);
  return client;
}

const roster = [
  { player_id: 'p1', name: 'Ada', forfeited: false },
  { player_id: 'p2', name: 'Bob', forfeited: false },
];

afterEach(() => {
  for (const client of clients.splice(0)) client.close();
  FakeWebSocket.instances = [];
});

test('webSocketUrl keeps path prefixes and maps schemes', () => {
  assert.equal(webSocketUrl('https://game.example/api'), 'wss://game.example/api/ws');
  assert.equal(webSocketUrl('http://localhost:3000/'), 'ws://localhost:3000/ws');
});

test('joins with name, stores token, and tracks roster, view and outcome', () => {
  const storage = memoryStorage();
  const client = makeClient({ storage });
  const events = [];
  for (const type of ['status', 'joined', 'players', 'state', 'ended']) {
    client.on(type, (detail) => events.push([type, detail]));
  }

  client.connect();
  const ws = FakeWebSocket.last();
  assert.equal(ws.url, 'wss://game.example/api/ws');
  ws.serverOpen();
  assert.deepEqual(ws.sent[0], {
    type: 'Join',
    room_id: 'ROOM42',
    player_token: null,
    name: 'Ada',
  });

  ws.serverSend({
    type: 'Joined',
    player_id: 'p1',
    player_token: 'tok-1',
    game_id: 'tictactoe',
    settings: { turn_seconds: 30 },
    players: roster.slice(0, 1),
  });
  assert.equal(client.status, 'joined');
  assert.equal(client.playerId, 'p1');
  assert.equal(client.gameId, 'tictactoe');
  assert.deepEqual(client.settings, { turn_seconds: 30 });
  assert.equal(client.isHost, true);
  assert.equal(client.hasSeat, true);
  assert.equal([...storage.data.values()][0], 'tok-1');

  ws.serverSend({ type: 'PlayersUpdate', players: roster });
  // The server's clock runs 60s ahead of this one.
  ws.serverSend({ type: 'StateUpdate', view: { turn: 'p1' }, server_time: Date.now() + 60_000 });
  ws.serverSend({ type: 'MatchEnded', outcome: { type: 'Winner', data: 'p1' } });

  const skew = client.serverNow() - Date.now();
  assert.ok(skew > 59_000 && skew <= 60_000, `clock skew ${skew}`);
  assert.deepEqual(client.players, roster);
  assert.deepEqual(client.view, { turn: 'p1' });
  assert.deepEqual(client.outcome, { type: 'Winner', data: 'p1' });
  assert.deepEqual(events.slice(0, 3), [
    ['status', 'connecting'],
    ['status', 'joined'],
    ['joined', {
      playerId: 'p1',
      gameId: 'tictactoe',
      settings: { turn_seconds: 30 },
      players: roster.slice(0, 1),
    }],
  ]);
  assert.deepEqual(events.slice(3).map(([type]) => type), ['players', 'state', 'ended']);
});

test('commands are sent once joined and refused before', () => {
  const client = makeClient();
  assert.throws(() => client.act({ cell: 1 }), /Cannot send Action while idle/);

  client.connect();
  const ws = FakeWebSocket.last();
  ws.serverOpen();
  ws.serverSend({ type: 'Joined', player_id: 'p1', player_token: 't', players: roster });

  client.start();
  client.act({ cell: 4 });
  client.kick('p2');
  assert.deepEqual(ws.sent.slice(1), [
    { type: 'StartGame' },
    { type: 'Action', payload: { cell: 4 } },
    { type: 'Kick', player_id: 'p2' },
  ]);
});

test('rejections and seated errors are events, not disconnects', () => {
  const client = makeClient();
  const seen = [];
  client.on('rejected', (detail) => seen.push(detail));
  client.on('error', (detail) => seen.push(detail));
  client.connect();
  const ws = FakeWebSocket.last();
  ws.serverOpen();
  ws.serverSend({ type: 'Joined', player_id: 'p2', player_token: 't', players: roster });

  ws.serverSend({ type: 'ActionRejected', reason: 'Not your turn' });
  ws.serverSend({ type: 'Error', message: 'Only the host can kick players' });
  assert.deepEqual(seen, [{ reason: 'Not your turn' }, { message: 'Only the host can kick players' }]);
  assert.equal(client.status, 'joined');
  assert.equal(client.isHost, false);
});

test('reconnects after a dropped connection and rejoins with the stored token', async () => {
  const client = makeClient();
  client.connect();
  const first = FakeWebSocket.last();
  first.serverOpen();
  first.serverSend({ type: 'Joined', player_id: 'p1', player_token: 'tok-1', players: roster });

  first.serverClose();
  assert.equal(client.status, 'reconnecting');
  await waitFor(() => FakeWebSocket.instances.length === 2);

  const second = FakeWebSocket.last();
  second.serverOpen();
  assert.equal(second.sent[0].player_token, 'tok-1');
  second.serverSend({ type: 'Joined', player_id: 'p1', player_token: 'tok-1', players: roster });
  assert.equal(client.status, 'joined');
});

test('a refused join stops the client and drops an invalid token', async () => {
  const storage = memoryStorage();
  const client = makeClient({ storage });
  client.connect();
  let ws = FakeWebSocket.last();
  ws.serverOpen();
  ws.serverSend({ type: 'Joined', player_id: 'p1', player_token: 'stale', players: roster });
  ws.serverClose();
  await waitFor(() => FakeWebSocket.instances.length === 2);

  let closed = null;
  client.on('closed', (detail) => { closed = detail; });
  ws = FakeWebSocket.last();
  ws.serverOpen();
  ws.serverSend({ type: 'Error', message: 'Invalid player token' });

  assert.deepEqual(closed, { reason: 'join-failed', message: 'Invalid player token' });
  assert.equal(client.status, 'closed');
  assert.equal(client.hasSeat, false);
  await sleep(40);
  assert.equal(FakeWebSocket.instances.length, 2, 'must not reconnect after a refused join');
});

test('kick and leave close the client for good and forget the seat', async () => {
  for (const [message, reason] of [['Kicked', 'kicked'], ['Left', 'left']]) {
    const client = makeClient();
    let closed = null;
    client.on('closed', (detail) => { closed = detail; });
    client.connect();
    const ws = FakeWebSocket.last();
    ws.serverOpen();
    ws.serverSend({ type: 'Joined', player_id: 'p2', player_token: 't', players: roster });
    if (reason === 'left') client.leave();

    const before = FakeWebSocket.instances.length;
    ws.serverSend({ type: message });
    assert.deepEqual(closed, { reason });
    assert.equal(client.hasSeat, false);
    await sleep(40);
    assert.equal(FakeWebSocket.instances.length, before);
  }
});

test('close() keeps the seat so connect() can reclaim it', () => {
  const client = makeClient();
  client.connect();
  const ws = FakeWebSocket.last();
  ws.serverOpen();
  ws.serverSend({ type: 'Joined', player_id: 'p1', player_token: 'tok-1', players: roster });

  client.close();
  assert.equal(client.status, 'closed');
  assert.equal(ws.readyState, 3);
  assert.equal(client.hasSeat, true);

  client.connect();
  FakeWebSocket.last().serverOpen();
  assert.equal(FakeWebSocket.last().sent[0].player_token, 'tok-1');
});

test('heartbeat pings, then drops a silent connection and reconnects', async () => {
  const client = makeClient({ heartbeatMs: 10 });
  client.connect();
  const ws = FakeWebSocket.last();
  ws.serverOpen();
  ws.serverSend({ type: 'Joined', player_id: 'p1', player_token: 't', players: roster });

  await waitFor(() => ws.sent.some((message) => message.type === 'Ping'));
  // The fake server never answers, so the client must give up on this socket.
  await waitFor(() => FakeWebSocket.instances.length === 2);
  assert.equal(ws.readyState, 3);
});

test('TurnApi calls endpoints under the path prefix and maps errors', async () => {
  const calls = [];
  const fakeFetch = async (url, init) => {
    calls.push([url.toString(), init.method, init.body]);
    if (url.pathname.endsWith('/games')) {
      return new Response(JSON.stringify({ games: [{ id: 'g', min_players: 2, max_players: 2 }] }));
    }
    const { game_id: gameId } = JSON.parse(init.body);
    if (gameId === 'nope') {
      return new Response(JSON.stringify({ error: 'unknown game_id: nope' }), { status: 400 });
    }
    const settings = JSON.parse(init.body).settings ?? { turn_seconds: null };
    return new Response(JSON.stringify({ room_id: 'ABC234', game_id: gameId, settings }), { status: 201 });
  };
  const api = new TurnApi('https://game.example/api', { fetch: fakeFetch });

  assert.deepEqual(await api.listGames(), [{ id: 'g', min_players: 2, max_players: 2 }]);
  assert.deepEqual(await api.createRoom('g'), {
    room_id: 'ABC234',
    game_id: 'g',
    settings: { turn_seconds: null },
  });
  assert.deepEqual(await api.createRoom('g', { turn_seconds: 30 }), {
    room_id: 'ABC234',
    game_id: 'g',
    settings: { turn_seconds: 30 },
  });
  await assert.rejects(api.createRoom('nope'), (err) => {
    assert.ok(err instanceof TurnApiError);
    assert.equal(err.status, 400);
    assert.equal(err.message, 'unknown game_id: nope');
    return true;
  });
  assert.deepEqual(calls.map(([url, method]) => [url, method]), [
    ['https://game.example/api/games', 'GET'],
    ['https://game.example/api/rooms', 'POST'],
    ['https://game.example/api/rooms', 'POST'],
    ['https://game.example/api/rooms', 'POST'],
  ]);
  assert.equal(calls[1][2], '{"game_id":"g"}');
  assert.equal(calls[2][2], '{"game_id":"g","settings":{"turn_seconds":30}}');
});
