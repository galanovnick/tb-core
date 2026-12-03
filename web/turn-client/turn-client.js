// Game-agnostic browser client for the turn-core server.
//
// A single dependency-free ES module: import it directly with
// `<script type="module">`, no bundler or build step needed.
//
// It wraps the HTTP API (list games, create rooms) and the WebSocket
// protocol: joining with a display name, remembering the seat token in
// localStorage, reconnecting with backoff, heartbeats, and keeping the latest
// roster, view and outcome. Game rules and rendering stay in the app.

/** @typedef {{ player_id: string, name: string, forfeited: boolean }} PlayerInfo */
/** @typedef {{ player_id: string, rank: number, score: number | null }} Standing */
/**
 * How a match ended. `Ranked` lists every player; rank 1 is best and tied
 * players share a rank.
 * @typedef {{ type: 'Winner', data: string } | { type: 'Winners', data: string[] }
 *   | { type: 'Ranked', data: Standing[] } | { type: 'Draw' }} GameOutcome
 */
/** @typedef {{ id: string, min_players: number, max_players: number, default_settings: unknown }} GameInfo */
/** @typedef {{ getItem(key: string): string | null, setItem(key: string, value: string): void, removeItem(key: string): void }} KeyValueStorage */

/**
 * Messages the server sends over the WebSocket (see core.MD, section 6).
 * @typedef {{ type: 'Joined', player_id: string, player_token: string, game_id: string,
 *     settings: unknown, players: PlayerInfo[] }
 *   | { type: 'PlayersUpdate', players: PlayerInfo[] }
 *   | { type: 'StateUpdate', view: unknown, server_time: number }
 *   | { type: 'ActionRejected', reason: string }
 *   | { type: 'MatchEnded', outcome: GameOutcome }
 *   | { type: 'Error', message: string }
 *   | { type: 'Pong' } | { type: 'Left' } | { type: 'Kicked' }} ServerMessage
 */

/**
 * Commands the client sends once seated (`Join` and `Ping` are internal).
 * @typedef {{ type: 'StartGame' } | { type: 'Action', payload: unknown }
 *   | { type: 'Kick', player_id: string } | { type: 'Leave' }} ClientCommand
 */

/**
 * Connection status of a {@link TurnClient}.
 * - `idle`: not started yet.
 * - `connecting`: first connection attempt in progress.
 * - `joined`: seated in the room; commands can be sent.
 * - `reconnecting`: connection lost, waiting to retry.
 * - `closed`: stopped; see the `closed` event for why.
 * @typedef {'idle' | 'connecting' | 'joined' | 'reconnecting' | 'closed'} ClientStatus
 */

/**
 * Why a client stopped.
 * - `user`: `close()` was called.
 * - `left`: the server confirmed `leave()`.
 * - `kicked`: the host removed this player.
 * - `join-failed`: the server refused the join (bad token, room full, ...).
 * @typedef {'user' | 'left' | 'kicked' | 'join-failed'} CloseReason
 */

const DEFAULTS = {
  heartbeatMs: 25_000,
  reconnectMinMs: 500,
  reconnectMaxMs: 10_000,
};

const INVALID_TOKEN = 'Invalid player token';

/** Error thrown by {@link TurnApi} when the server answers with a non-2xx status. */
export class TurnApiError extends Error {
  /**
   * @param {number} status HTTP status code.
   * @param {string} message Error text from the server's `{ "error": ... }` body.
   */
  constructor(status, message) {
    super(message);
    this.name = 'TurnApiError';
    /** HTTP status code. */
    this.status = status;
  }
}

/**
 * Resolve `path` against the server URL, keeping any path prefix
 * (`https://host/game-api` + `rooms` -> `https://host/game-api/rooms`).
 * @param {string} serverUrl
 * @param {string} path Relative path without a leading slash.
 * @returns {URL}
 */
function endpoint(serverUrl, path) {
  const base = serverUrl.endsWith('/') ? serverUrl : `${serverUrl}/`;
  return new URL(path, base);
}

/**
 * WebSocket URL for a server's HTTP URL (`http` -> `ws`, `https` -> `wss`).
 * @param {string} serverUrl e.g. `https://game.example.com`.
 * @returns {string}
 */
export function webSocketUrl(serverUrl) {
  const url = endpoint(serverUrl, 'ws');
  url.protocol = url.protocol === 'https:' ? 'wss:' : 'ws:';
  return url.toString();
}

function defaultServerUrl() {
  const origin = globalThis.location?.origin;
  if (!origin || origin === 'null') {
    throw new Error('serverUrl is required outside a web page');
  }
  return origin;
}

/** @returns {KeyValueStorage} */
function defaultStorage() {
  try {
    // Accessing localStorage throws in some sandboxed iframes and privacy modes.
    const storage = globalThis.localStorage;
    if (storage) return storage;
  } catch {
    // Fall through to in-memory storage.
  }
  const memory = new Map();
  return {
    getItem: (key) => memory.get(key) ?? null,
    setItem: (key, value) => memory.set(key, value),
    removeItem: (key) => memory.delete(key),
  };
}

/**
 * Thin wrapper over the server's HTTP endpoints.
 *
 * @example
 * const api = new TurnApi('https://game.example.com');
 * const games = await api.listGames();
 * const { room_id } = await api.createRoom(games[0].id);
 */
export class TurnApi {
  #serverUrl;
  #fetch;

  /**
   * @param {string} [serverUrl] Server origin, optionally with a path prefix.
   *   Defaults to the current page's origin.
   * @param {{ fetch?: typeof fetch }} [options] `fetch` override (for tests).
   */
  constructor(serverUrl = defaultServerUrl(), options = {}) {
    this.#serverUrl = serverUrl;
    this.#fetch = options.fetch ?? globalThis.fetch.bind(globalThis);
  }

  /**
   * List the games the server can host.
   * @returns {Promise<GameInfo[]>}
   * @throws {TurnApiError} On a non-2xx response.
   */
  async listGames() {
    const body = await this.#request('GET', 'games');
    return body.games;
  }

  /**
   * Create a lobby room for `gameId`.
   * @param {string} gameId A game `id` from {@link TurnApi#listGames}.
   * @param {unknown} [settings] Game-specific room settings. Omitted fields
   *   (or omitting `settings` entirely) take the game's defaults.
   * @returns {Promise<{ room_id: string, game_id: string, settings: unknown }>}
   *   `settings` is the complete, validated settings the room will use.
   * @throws {TurnApiError} On a non-2xx response (400 for an unknown game or
   *   invalid settings).
   */
  createRoom(gameId, settings) {
    const body = settings === undefined
      ? { game_id: gameId }
      : { game_id: gameId, settings };
    return this.#request('POST', 'rooms', body);
  }

  /**
   * @param {'GET' | 'POST'} method
   * @param {string} path Relative path without a leading slash.
   * @param {object} [body] JSON request body.
   * @returns {Promise<any>} Parsed JSON response body.
   */
  async #request(method, path, body) {
    const response = await this.#fetch(endpoint(this.#serverUrl, path), {
      method,
      headers: body ? { 'Content-Type': 'application/json' } : undefined,
      body: body ? JSON.stringify(body) : undefined,
    });
    const data = await response.json().catch(() => ({}));
    if (!response.ok) {
      throw new TurnApiError(response.status, data.error ?? response.statusText);
    }
    return data;
  }
}

/**
 * One player's connection to one room.
 *
 * Events (payload in `event.detail`, or the callback argument of `on()`):
 * - `status`: {@link ClientStatus}, on every change.
 * - `joined`: `{ playerId, gameId, settings, players }` after each successful (re)join.
 * - `players`: `PlayerInfo[]` when the roster changes.
 * - `state`: the game's view for this player.
 * - `rejected`: `{ reason }` when an action was refused.
 * - `ended`: {@link GameOutcome}.
 * - `error`: `{ message }` for server errors while seated.
 * - `closed`: `{ reason: CloseReason, message? }` when the client stops for good.
 * - `message`: every raw server message, for anything not covered above.
 *
 * @example
 * const client = new TurnClient({ roomId: 'K7QM2X', name: 'Ada' });
 * client.on('state', (view) => render(view));
 * client.on('ended', (outcome) => showResult(outcome));
 * client.connect();
 * // later: client.start(); client.act({ cell: 4 });
 */
export class TurnClient extends EventTarget {
  #roomId;
  #name;
  #wsUrl;
  #storage;
  #tokenKey;
  #WebSocket;
  #heartbeatMs;
  #reconnectMinMs;
  #reconnectMaxMs;

  /** @type {WebSocket | null} */
  #ws = null;
  /** @type {ClientStatus} */
  #status = 'idle';
  #wantOpen = false;
  #attempt = 0;
  /** @type {ReturnType<typeof setTimeout> | undefined} */
  #retryTimer;
  /** @type {ReturnType<typeof setInterval> | undefined} */
  #heartbeatTimer;
  #lastMessageAt = 0;

  /** @type {string | null} */
  #playerId = null;
  /** @type {string | null} */
  #gameId = null;
  /** @type {unknown} */
  #settings = null;
  /** Estimated `server clock - local clock`, in milliseconds. */
  #clockOffsetMs = 0;
  /** @type {PlayerInfo[]} */
  #players = [];
  /** @type {unknown} */
  #view = null;
  /** @type {GameOutcome | null} */
  #outcome = null;

  /**
   * @param {object} options
   * @param {string} options.roomId Room code to join.
   * @param {string} [options.name] Display name (1-24 characters). Sent on
   *   every join, so changing it here takes effect on the next reconnect.
   * @param {string} [options.serverUrl] Server origin, optionally with a path
   *   prefix. Defaults to the current page's origin.
   * @param {KeyValueStorage} [options.storage] Where the seat token is kept.
   *   Defaults to `localStorage`, or memory when unavailable.
   * @param {typeof WebSocket} [options.WebSocket] WebSocket implementation
   *   override (for tests or non-browser runtimes).
   * @param {number} [options.heartbeatMs] Ping interval; the connection is
   *   considered dead after two intervals of silence. Default 25000.
   * @param {number} [options.reconnectMinMs] First retry delay. Default 500.
   * @param {number} [options.reconnectMaxMs] Retry delay cap. Default 10000.
   */
  constructor(options) {
    super();
    if (!options?.roomId) throw new Error('roomId is required');
    const serverUrl = options.serverUrl ?? defaultServerUrl();
    this.#roomId = options.roomId;
    this.#name = options.name ?? null;
    this.#wsUrl = webSocketUrl(serverUrl);
    this.#storage = options.storage ?? defaultStorage();
    this.#tokenKey = `turn-core:${this.#wsUrl}:${this.#roomId}`;
    this.#WebSocket = options.WebSocket ?? globalThis.WebSocket;
    this.#heartbeatMs = options.heartbeatMs ?? DEFAULTS.heartbeatMs;
    this.#reconnectMinMs = options.reconnectMinMs ?? DEFAULTS.reconnectMinMs;
    this.#reconnectMaxMs = options.reconnectMaxMs ?? DEFAULTS.reconnectMaxMs;
  }

  /** @returns {ClientStatus} */
  get status() { return this.#status; }
  /** Room code this client joins. */
  get roomId() { return this.#roomId; }
  /** This player's seat ID (`p1`, ...) once joined, else `null`. */
  get playerId() { return this.#playerId; }
  /** Game this room plays, once joined, else `null`. */
  get gameId() { return this.#gameId; }
  /** The room's game settings, once joined, else `null`. */
  get settings() { return this.#settings; }
  /** Latest roster, in join order. */
  get players() { return this.#players; }
  /** Latest game view for this player (shape defined by the game), or `null` before the match starts. */
  get view() { return this.#view; }
  /** Final outcome once the match ended, else `null`. */
  get outcome() { return this.#outcome; }
  /** Whether a seat token is stored, i.e. the next join reclaims a seat. */
  get hasSeat() { return this.#storage.getItem(this.#tokenKey) !== null; }

  /**
   * Current time on the server's clock (Unix milliseconds), estimated from
   * the `server_time` of the latest state update. Use it to count down to
   * deadlines in a game's view, which are server timestamps.
   * @returns {number}
   */
  serverNow() { return Date.now() + this.#clockOffsetMs; }

  /** Whether this player is the host (first seat that has not forfeited). */
  get isHost() {
    const host = this.#players.find((player) => !player.forfeited);
    return host !== undefined && host.player_id === this.#playerId;
  }

  /**
   * Subscribe to an event and receive its `detail` directly.
   * @param {string} type Event name (see the class description).
   * @param {(detail: any) => void} callback
   * @returns {() => void} Function that removes the listener.
   */
  on(type, callback) {
    /** @param {Event} event */
    const listener = (event) => callback(/** @type {CustomEvent} */ (event).detail);
    this.addEventListener(type, listener);
    return () => this.removeEventListener(type, listener);
  }

  /** Connect and join (or rejoin with the stored token). Safe to call twice. */
  connect() {
    if (this.#wantOpen) return;
    this.#wantOpen = true;
    this.#attempt = 0;
    this.#open('connecting');
  }

  /** Disconnect without giving up the seat; `connect()` reclaims it later. */
  close() {
    this.#stop('user');
  }

  /** Host only: start the match. */
  start() { this.#send({ type: 'StartGame' }); }

  /**
   * Submit a game action. Its shape is defined by the game.
   * @param {unknown} payload
   */
  act(payload) { this.#send({ type: 'Action', payload }); }

  /**
   * Host only: remove a player (freed in the lobby, forfeited mid-match).
   * @param {string} playerId
   */
  kick(playerId) { this.#send({ type: 'Kick', player_id: playerId }); }

  /**
   * Give up the seat (forfeits an active match). The client closes with
   * reason `left` once the server confirms, and forgets the seat token.
   */
  leave() { this.#send({ type: 'Leave' }); }

  /** Forget the stored seat token, so the next `connect()` takes a new seat. */
  forgetSeat() { this.#storage.removeItem(this.#tokenKey); }

  /**
   * @param {string} type
   * @param {unknown} detail
   */
  #emit(type, detail) {
    this.dispatchEvent(new CustomEvent(type, { detail }));
  }

  /** @param {ClientStatus} status */
  #setStatus(status) {
    if (this.#status === status) return;
    this.#status = status;
    this.#emit('status', status);
  }

  /**
   * @param {ClientCommand} message
   * @throws {Error} If not seated in the room yet.
   */
  #send(message) {
    if (this.#status !== 'joined' || !this.#ws) {
      throw new Error(`Cannot send ${message.type} while ${this.#status}`);
    }
    this.#ws.send(JSON.stringify(message));
  }

  /** @param {ClientStatus} status Status to show while connecting. */
  #open(status) {
    this.#setStatus(status);
    const ws = new this.#WebSocket(this.#wsUrl);
    this.#ws = ws;

    ws.onopen = () => {
      this.#lastMessageAt = Date.now();
      ws.send(JSON.stringify({
        type: 'Join',
        room_id: this.#roomId,
        player_token: this.#storage.getItem(this.#tokenKey),
        name: this.#name,
      }));
      this.#startHeartbeat();
    };
    ws.onmessage = (event) => {
      /** @type {ServerMessage} */
      let message;
      try {
        message = JSON.parse(event.data);
      } catch {
        return; // Ignore frames that are not JSON.
      }
      this.#handle(message);
    };
    // `onerror` is always followed by `onclose`, which does the cleanup.
    ws.onerror = () => {};
    ws.onclose = () => this.#dropSocket();
  }

  /** @param {ServerMessage} message */
  #handle(message) {
    this.#lastMessageAt = Date.now();
    this.#emit('message', message);

    switch (message.type) {
      case 'Joined':
        this.#storage.setItem(this.#tokenKey, message.player_token);
        this.#playerId = message.player_id;
        this.#gameId = message.game_id;
        this.#settings = message.settings;
        this.#players = message.players;
        this.#attempt = 0;
        this.#setStatus('joined');
        this.#emit('joined', {
          playerId: message.player_id,
          gameId: message.game_id,
          settings: message.settings,
          players: message.players,
        });
        break;
      case 'PlayersUpdate':
        this.#players = message.players;
        this.#emit('players', message.players);
        break;
      case 'StateUpdate':
        // Ignores network latency, which is small next to turn timers.
        if (typeof message.server_time === 'number') {
          this.#clockOffsetMs = message.server_time - Date.now();
        }
        this.#view = message.view;
        this.#emit('state', message.view);
        break;
      case 'ActionRejected':
        this.#emit('rejected', { reason: message.reason });
        break;
      case 'MatchEnded':
        this.#outcome = message.outcome;
        this.#emit('ended', message.outcome);
        break;
      case 'Left':
        this.forgetSeat();
        this.#stop('left');
        break;
      case 'Kicked':
        this.forgetSeat();
        this.#stop('kicked');
        break;
      case 'Error':
        if (this.#status === 'joined') {
          this.#emit('error', { message: message.message });
        } else {
          // Before `Joined`, an error is the server refusing the join.
          if (message.message === INVALID_TOKEN) this.forgetSeat();
          this.#stop('join-failed', message.message);
        }
        break;
      default:
        // `Pong` and message types added later need no handling.
        break;
    }
  }

  #startHeartbeat() {
    clearInterval(this.#heartbeatTimer);
    this.#heartbeatTimer = setInterval(() => {
      if (Date.now() - this.#lastMessageAt > 2 * this.#heartbeatMs) {
        // No traffic for two intervals: the connection is silently dead.
        this.#dropSocket();
      } else if (this.#ws?.readyState === 1) {
        this.#ws.send(JSON.stringify({ type: 'Ping' }));
      }
    }, this.#heartbeatMs);
  }

  /** Detach the current socket and, unless stopped, schedule a reconnect. */
  #dropSocket() {
    const ws = this.#ws;
    if (!ws) return;
    this.#ws = null;
    ws.onopen = ws.onmessage = ws.onerror = ws.onclose = null;
    if (ws.readyState <= 1) ws.close();
    clearInterval(this.#heartbeatTimer);

    if (!this.#wantOpen) return;
    // Exponential backoff with jitter so a server restart is not stampeded.
    const ceiling = Math.min(this.#reconnectMaxMs, this.#reconnectMinMs * 2 ** this.#attempt);
    const delay = ceiling / 2 + Math.random() * (ceiling / 2);
    this.#attempt += 1;
    this.#setStatus('reconnecting');
    this.#retryTimer = setTimeout(() => this.#open('reconnecting'), delay);
  }

  /**
   * @param {CloseReason} reason
   * @param {string} [message]
   */
  #stop(reason, message) {
    if (!this.#wantOpen && this.#status === 'closed') return;
    this.#wantOpen = false;
    clearTimeout(this.#retryTimer);
    this.#dropSocket();
    this.#setStatus('closed');
    this.#emit('closed', message === undefined ? { reason } : { reason, message });
  }
}
