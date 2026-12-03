// Tic-tac-toe web UI. Talks to the server only through the game-agnostic
// turn-client module; everything here is specific to this game's view.

import { TurnApi, TurnClient } from '/client/turn-client.js';

const GAME_ID = 'tictactoe';
const NAME_KEY = 'tictactoe-name';
const THEME_KEY = 'tictactoe-theme';

/**
 * The game's per-player view (`TicTacToeView` in games/tictactoe/src/lib.rs).
 * @typedef {'X' | 'O'} Mark
 * @typedef {{ kind: 'line', winner: string, line: number[] }
 *   | { kind: 'draw' } | { kind: 'timeout', loser: string }} Finish
 * @typedef {{
 *   board: (Mark | null)[], x_player: string, o_player: string,
 *   your_mark: Mark | null, current_turn: string, your_turn: boolean,
 *   turn_deadline: number | null, finish: Finish | null,
 * }} View
 * @typedef {{ turn_seconds: number | null }} Settings
 */

/** @param {string} id */
const $ = (id) => /** @type {HTMLElement} */ (document.getElementById(id));
/** @param {string} id */
const input = (id) => /** @type {HTMLInputElement} */ ($(id));

const api = new TurnApi();
/** @type {TurnClient | null} */
let client = null;
/** @type {ReturnType<typeof setInterval> | undefined} */
let clockTimer;

// ---- Theme ----------------------------------------------------------------

/** @param {'light' | 'dark'} theme */
function applyTheme(theme) {
  document.documentElement.dataset.theme = theme;
  $('theme').textContent = theme === 'dark' ? 'Light' : 'Dark';
  localStorage.setItem(THEME_KEY, theme);
}

const prefersDark = window.matchMedia('(prefers-color-scheme: dark)').matches;
applyTheme(
  /** @type {'light' | 'dark'} */ (localStorage.getItem(THEME_KEY) ?? (prefersDark ? 'dark' : 'light')),
);
$('theme').addEventListener('click', () => {
  applyTheme(document.documentElement.dataset.theme === 'dark' ? 'light' : 'dark');
});

// ---- Screens --------------------------------------------------------------

/** @param {string} [message] Shown above the lobby when set. */
function showNotice(message) {
  $('notice').textContent = message ?? '';
  $('notice').hidden = !message;
}

/** @param {string | null} roomId */
function setRoomInUrl(roomId) {
  const url = new URL(window.location.href);
  if (roomId) url.searchParams.set('room', roomId);
  else url.searchParams.delete('room');
  history.replaceState(null, '', url);
}

/** @param {string} [notice] */
function showLobby(notice) {
  clearInterval(clockTimer);
  client = null;
  setRoomInUrl(null);
  $('match').hidden = true;
  $('lobby').hidden = false;
  showNotice(notice);
}

/** @returns {string | null} The entered name, or null after flagging the field. */
function playerName() {
  const field = input('name');
  const name = field.value.trim();
  field.setAttribute('aria-invalid', name ? 'false' : 'true');
  if (!name) {
    field.focus();
    return null;
  }
  // The tab's own copy wins, so two tabs can be two differently named players.
  sessionStorage.setItem(NAME_KEY, name);
  localStorage.setItem(NAME_KEY, name);
  return name;
}

// ---- Joining --------------------------------------------------------------

/**
 * @param {string} roomId
 * @param {string} name
 */
function enterRoom(roomId, name) {
  client?.close();
  showNotice();
  setRoomInUrl(roomId);
  $('lobby').hidden = true;
  $('match').hidden = false;
  $('room-label').textContent = roomId;
  $('timer-label').textContent = '';
  $('new-game').hidden = true;
  $('leave').hidden = false;

  // Seat tokens live per tab, so two tabs can be the two players and a
  // reload still reclaims the seat.
  const current = new TurnClient({ roomId, name, storage: sessionStorage });
  client = current;
  current.on('status', () => render(current));
  current.on('joined', () => {
    const settings = /** @type {Settings} */ (current.settings);
    $('timer-label').textContent = settings?.turn_seconds
      ? `${settings.turn_seconds}s per move`
      : 'No turn timer';
    render(current);
  });
  // The server starts the match itself once both seats are taken.
  current.on('players', () => render(current));
  current.on('state', () => render(current));
  current.on('ended', () => render(current));
  current.on('rejected', ({ reason }) => flashStatus(reason));
  current.on('error', ({ message }) => flashStatus(message));
  current.on('closed', ({ reason, message }) => {
    if (client !== current) return;
    switch (reason) {
      case 'left': showLobby(); break;
      case 'kicked': showLobby('You were removed from the room.'); break;
      case 'join-failed': showLobby(`Could not join ${roomId}: ${message}`); break;
      default: break;
    }
  });
  current.connect();

  clearInterval(clockTimer);
  clockTimer = setInterval(() => renderClock(current), 200);
}

$('create').addEventListener('click', async () => {
  const name = playerName();
  if (!name) return;
  const seconds = /** @type {HTMLSelectElement} */ ($('timer')).value;
  /** @type {Settings} */
  const settings = { turn_seconds: seconds ? Number(seconds) : null };
  try {
    const room = await api.createRoom(GAME_ID, settings);
    enterRoom(room.room_id, name);
  } catch (err) {
    showNotice(`Could not create a game: ${/** @type {Error} */ (err).message}`);
  }
});

$('join').addEventListener('click', () => {
  const name = playerName();
  const roomId = input('room-code').value.trim().toUpperCase();
  if (!name) return;
  if (!roomId) {
    input('room-code').focus();
    return;
  }
  enterRoom(roomId, name);
});

$('leave').addEventListener('click', () => {
  if (client?.status === 'joined') client.leave();
  else showLobby();
});

$('new-game').addEventListener('click', () => {
  client?.close();
  showLobby();
});

$('copy-link').addEventListener('click', async () => {
  const button = $('copy-link');
  try {
    await navigator.clipboard.writeText(window.location.href);
    button.textContent = 'Link copied';
  } catch {
    button.textContent = window.location.href;
  }
  setTimeout(() => { button.textContent = 'Copy invite link'; }, 2000);
});

// ---- Rendering ------------------------------------------------------------

/** @param {TurnClient} current */
function nameOf(current, /** @type {string} */ playerId) {
  return current.players.find((p) => p.player_id === playerId)?.name ?? playerId;
}

/** @param {TurnClient} current */
function statusText(current) {
  const view = /** @type {View | null} */ (current.view);
  if (current.status === 'connecting') return 'Connecting...';
  if (current.status === 'reconnecting') return 'Connection lost, reconnecting...';
  if (!view) {
    return current.players.length < 2
      ? 'Waiting for an opponent. Share the invite link.'
      : 'Starting...';
  }
  const finish = view.finish;
  if (finish) {
    switch (finish.kind) {
      case 'line':
        return finish.winner === current.playerId ? 'You won!' : `${nameOf(current, finish.winner)} won.`;
      case 'timeout':
        return finish.loser === current.playerId
          ? 'You ran out of time.'
          : `${nameOf(current, finish.loser)} ran out of time. You won!`;
      case 'draw':
        return 'Draw.';
      default:
        return 'Game over.';
    }
  }
  if (current.outcome) {
    // Ended without a board result: the opponent forfeited.
    return 'Your opponent left. You won!';
  }
  return view.your_turn ? 'Your turn' : `${nameOf(current, view.current_turn)}'s turn`;
}

/** @param {string} message Briefly replaces the status line. */
function flashStatus(message) {
  const status = $('status');
  status.textContent = message;
  status.dataset.flash = 'true';
  setTimeout(() => {
    delete status.dataset.flash;
    if (client) render(client);
  }, 1500);
}

/** @param {TurnClient} current */
function render(current) {
  if (client !== current) return;
  const view = /** @type {View | null} */ (current.view);
  const over = Boolean(view?.finish || current.outcome);

  const players = $('players');
  players.replaceChildren(...current.players.map((player) => {
    const li = document.createElement('li');
    const mark = view?.x_player === player.player_id ? 'X' : view?.o_player === player.player_id ? 'O' : null;
    if (mark) {
      const span = document.createElement('span');
      span.className = `mark mark-${mark}`;
      span.textContent = mark;
      li.append(span);
    }
    li.append(player.name + (player.player_id === current.playerId ? ' (you)' : ''));
    li.classList.toggle('active', !over && view?.current_turn === player.player_id);
    li.classList.toggle('gone', player.forfeited);
    return li;
  }));

  if (!$('status').dataset.flash) $('status').textContent = statusText(current);

  const board = $('board');
  const winLine = view?.finish?.kind === 'line' ? view.finish.line : [];
  const canMove = Boolean(view?.your_turn) && !over && current.status === 'joined';
  board.classList.toggle('waiting', !canMove);
  board.replaceChildren(...Array.from({ length: 9 }, (_, cell) => {
    const button = document.createElement('button');
    const mark = view?.board[cell] ?? null;
    button.type = 'button';
    button.textContent = mark ?? '';
    button.setAttribute('aria-label', `Cell ${cell + 1}${mark ? `, ${mark}` : ', empty'}`);
    if (mark) button.classList.add(`mark-${mark}`);
    if (winLine.includes(cell)) button.classList.add('win');
    button.disabled = !canMove || mark !== null;
    button.addEventListener('click', () => current.act({ cell }));
    return button;
  }));

  $('leave').hidden = over;
  $('new-game').hidden = !over;
  renderClock(current);
}

/** @param {TurnClient} current */
function renderClock(current) {
  if (client !== current) return;
  const view = /** @type {View | null} */ (current.view);
  const settings = /** @type {Settings | null} */ (current.settings);
  const clock = /** @type {HTMLProgressElement} */ ($('clock'));
  const deadline = view?.finish || current.outcome ? null : view?.turn_deadline;
  if (!deadline || !settings?.turn_seconds) {
    clock.hidden = true;
    return;
  }
  const remainingMs = Math.max(0, deadline - current.serverNow());
  clock.hidden = false;
  clock.max = settings.turn_seconds * 1000;
  clock.value = remainingMs;
  clock.title = `${Math.ceil(remainingMs / 1000)}s left`;
  if (!$('status').dataset.flash) {
    const base = statusText(current);
    $('status').textContent = `${base} (${Math.ceil(remainingMs / 1000)}s)`;
  }
}

// ---- Start ----------------------------------------------------------------

input('name').value = sessionStorage.getItem(NAME_KEY) ?? localStorage.getItem(NAME_KEY) ?? '';
const roomFromUrl = new URL(window.location.href).searchParams.get('room');
if (roomFromUrl) {
  const roomId = roomFromUrl.toUpperCase();
  input('room-code').value = roomId;
  const name = input('name').value.trim();
  if (name) enterRoom(roomId, name);
  else showNotice(`Enter your name to join room ${roomId}.`);
}
