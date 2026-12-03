# turn-client

A game-agnostic browser client for the turn-core server: one ES module
([turn-client.js](turn-client.js)), no dependencies, no build step.

It handles the HTTP API and the WebSocket protocol: joining with a display
name, remembering the seat token, reconnecting with backoff, heartbeats, and
keeping the latest roster, view and outcome. Your game code only renders
`view` and calls `act(payload)`.

## Usage

Copy `turn-client.js` next to your page (or serve this folder) and import it:

```html
<script type="module">
  import { TurnApi, TurnClient } from './turn-client.js';

  const serverUrl = 'https://game.example.com';

  // Create a room (or get a code from a friend).
  const { room_id } = await new TurnApi(serverUrl).createRoom('race21');

  const client = new TurnClient({ serverUrl, roomId: room_id, name: 'Ada' });
  client.on('players', (players) => renderRoster(players, client.isHost));
  client.on('state', (view) => renderBoard(view));
  client.on('rejected', ({ reason }) => toast(reason));
  client.on('ended', (outcome) => showResult(outcome));
  client.on('closed', ({ reason, message }) => showClosed(reason, message));
  client.connect();

  // From UI handlers:
  // client.start();             host only, in the lobby
  // client.act({ add: 2 });     game-specific payload
  // client.kick('p2');          host only
  // client.leave();             frees the seat, or forfeits a running match
</script>
```

`serverUrl` defaults to the page's origin, and may include a path prefix when
the server sits behind a reverse proxy (`https://example.com/game-api`).

## API

| Member | Description |
| :--- | :--- |
| `new TurnApi(serverUrl?)` | `listGames()` (each with `default_settings`), `createRoom(gameId, settings?)` (resolves to `{ room_id, game_id, settings }`). Throws `TurnApiError` (`.status`, `.message`) on non-2xx. |
| `new TurnClient(options)` | `roomId` (required), `name`, `serverUrl`, `storage`, `heartbeatMs` (25000), `reconnectMinMs` (500), `reconnectMaxMs` (10000), `WebSocket`. |
| `connect()` / `close()` | Start, or stop without giving up the seat. |
| `start()`, `act(payload)`, `kick(playerId)`, `leave()` | Commands. They throw if the client is not `joined`. |
| `forgetSeat()` | Drop the stored token so the next `connect()` takes a new seat. |
| `status`, `playerId`, `gameId`, `settings`, `players`, `view`, `outcome`, `isHost`, `hasSeat`, `roomId` | Current state. `gameId` and `settings` are `null` until joined. |
| `serverNow()` | Estimated server clock in Unix ms (from each update's `server_time`). Count down to deadlines in a view with `deadline - client.serverNow()`. |
| `on(type, callback)` | Subscribe with the event's `detail`; returns an unsubscribe function. Plain `addEventListener` works too (`event.detail`). |

### Events

| Event | `detail` |
| :--- | :--- |
| `status` | `'idle' \| 'connecting' \| 'joined' \| 'reconnecting' \| 'closed'` |
| `joined` | `{ playerId, gameId, settings, players }`, after every (re)join |
| `players` | `PlayerInfo[]` (`{ player_id, name, forfeited }`), in join order |
| `state` | The game's view for this player |
| `rejected` | `{ reason }` for a refused action |
| `ended` | `GameOutcome` (`{ type: 'Winner', data }`, `{ type: 'Winners', data }`, `{ type: 'Ranked', data: [{ player_id, rank, score? }] }`, `{ type: 'Draw' }`) |
| `error` | `{ message }` for other server errors while seated |
| `closed` | `{ reason: 'user' \| 'left' \| 'kicked' \| 'join-failed', message? }` |
| `message` | Every raw server message |

### Connection behavior

- The seat token is kept in `localStorage` under a key per server and room, so
  a page reload rejoins the same seat. Pass `storage: sessionStorage` for one
  seat per tab (the playground does this), or any `{ getItem, setItem, removeItem }`.
- Dropped connections are retried with exponential backoff and jitter. Being
  kicked, leaving, or having the join refused (bad token, room full, game
  already started, invalid name) stops the client for good instead.
- An app-level `Ping` is sent every `heartbeatMs`. After two intervals with
  no traffic the socket is treated as dead and replaced.
- Commands are never queued across reconnects: a move made while offline
  throws, so the UI can disable controls whenever `status !== 'joined'`.

## A complete game

[games/tictactoe/web](../../games/tictactoe/web) is a full game UI built on
this module (settings, turn timer countdown, invite links). Run it with
`cargo run -p game-server` and open <http://localhost:3000/tictactoe/>.

## Playground and dev server

[playground.html](playground.html) is a generic test bench: create rooms,
join, see the roster and your view, send raw JSON actions, kick, leave.

```bash
cargo run -p turn-server --example dev_server
```

```bash
python3 -m http.server 8000 --directory web
```

Open <http://localhost:8000/turn-client/playground.html> in two tabs and play
`race21` (actions look like `{ "add": 2 }`). The dev server keeps rooms in
memory only.

## Development

The module itself has no dependencies. The tooling needs Node 22+ (pinned in
`.node-version`; with fnm, `cd` into this folder picks it up) and one dev
dependency, TypeScript, used only to type-check the JSDoc (nothing is
compiled).

```bash
cd web/turn-client && npm install
```

| Command | What it does |
| :--- | :--- |
| `npm test` | Unit tests with Node's built-in runner and a fake WebSocket. |
| `npm run test:e2e` | Builds and starts the real `dev_server` on a free port (needs `cargo`), then drives it with real `TurnClient`s over Node's built-in WebSocket. |
| `npm run typecheck` | `tsc` in strict mode over `turn-client.js` and `playground.js`. |
| `npm run check` | All of the above. |
