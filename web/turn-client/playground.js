// Wiring for playground.html: a generic UI over turn-client.js.

import { TurnApi, TurnClient } from './turn-client.js';

/**
 * @param {string} id
 * @returns {HTMLElement}
 */
function el(id) {
  const node = document.getElementById(id);
  if (!node) throw new Error(`#${id} is missing from playground.html`);
  return node;
}

/** @param {string} id */
const field = (id) => /** @type {HTMLInputElement | HTMLSelectElement | HTMLTextAreaElement} */ (el(id));
/** @param {string} id */
const button = (id) => /** @type {HTMLButtonElement} */ (el(id));
const LOG_LIMIT = 60;

/** @type {TurnClient | null} */
let client = null;

/**
 * @param {string} text
 * @param {boolean} [isError]
 */
function log(text, isError = false) {
  const item = document.createElement('li');
  item.textContent = `${new Date().toLocaleTimeString()}  ${text}`;
  if (isError) item.className = 'err';
  el('log').prepend(item);
  while (el('log').children.length > LOG_LIMIT) el('log').lastChild?.remove();
}

/** @param {unknown} err */
const errorText = (err) => (err instanceof Error ? err.message : String(err));

function api() {
  return new TurnApi(field('server-url').value.trim());
}

// --- Theme ------------------------------------------------------------------

/** @param {'light' | 'dark'} theme */
function applyTheme(theme) {
  document.documentElement.dataset.theme = theme;
  el('theme').textContent = theme === 'dark' ? 'Light' : 'Dark';
  localStorage.setItem('playground-theme', theme);
}

const storedTheme = localStorage.getItem('playground-theme');
applyTheme(
  storedTheme === 'dark' || storedTheme === 'light'
    ? storedTheme
    : (matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light'),
);
el('theme').addEventListener('click', () => {
  applyTheme(document.documentElement.dataset.theme === 'dark' ? 'light' : 'dark');
});

// --- Rooms over HTTP ----------------------------------------------------------

el('load-games').addEventListener('click', async () => {
  try {
    const games = await api().listGames();
    el('game').replaceChildren(...games.map((game) => {
      const option = document.createElement('option');
      option.value = game.id;
      option.textContent = `${game.id} (${game.min_players}-${game.max_players} players)`;
      return option;
    }));
    log(`Loaded ${games.length} game(s)`);
  } catch (err) {
    log(`Load games failed: ${errorText(err)}`, true);
  }
});

el('create-room').addEventListener('click', async () => {
  const gameId = field('game').value;
  if (!gameId) {
    log('Pick a game first', true);
    return;
  }
  try {
    const room = await api().createRoom(gameId);
    field('room-id').value = room.room_id;
    log(`Created room ${room.room_id}`);
  } catch (err) {
    log(`Create room failed: ${errorText(err)}`, true);
  }
});

// --- Room session over WebSocket ---------------------------------------------

function renderPlayers() {
  // Narrow the module-level `client` once; closures below cannot see narrowing.
  const current = client;
  if (!current) {
    el('players').replaceChildren();
    return;
  }
  const rows = current.players.map((player) => {
    const row = document.createElement('tr');
    if (player.forfeited) row.className = 'forfeited';

    const seat = document.createElement('td');
    seat.textContent = player.player_id;
    const name = document.createElement('td');
    name.textContent = player.name;
    const tags = [];
    if (player.player_id === current.playerId) tags.push('you');
    if (!player.forfeited && player === current.players.find((p) => !p.forfeited)) tags.push('host');
    if (tags.length) {
      const tag = document.createElement('span');
      tag.className = 'tag';
      tag.textContent = tags.join(', ');
      name.append(tag);
    }

    const actions = document.createElement('td');
    if (current.isHost && player.player_id !== current.playerId && !player.forfeited) {
      const kick = document.createElement('button');
      kick.className = 'outline secondary';
      kick.textContent = 'Kick';
      kick.addEventListener('click', () => current.kick(player.player_id));
      actions.append(kick);
    }
    row.append(seat, name, actions);
    return row;
  });
  el('players').replaceChildren(...rows);
}

function renderControls() {
  const current = client;
  const joined = current !== null && current.status === 'joined';
  const running = current !== null && current.status !== 'closed';
  button('join').disabled = running;
  button('close').disabled = !running;
  button('start').disabled = !joined || !current.isHost || current.view !== null;
  button('leave').disabled = !joined;
  button('act').disabled = !joined || current.outcome !== null;
  el('status').textContent = current?.status ?? 'idle';
  el('me').textContent = current?.playerId ? `as ${current.playerId}` : '';
}

/** @param {import('./turn-client.js').GameOutcome} outcome */
function describeOutcome(outcome) {
  switch (outcome.type) {
    case 'Winner': return `Winner: ${outcome.data}`;
    case 'Winners': return `Winners: ${outcome.data.join(', ')}`;
    case 'Ranked': return `Ranking: ${outcome.data
      .map((s) => `${s.rank}. ${s.player_id}${s.score === null ? '' : ` (${s.score})`}`)
      .join(', ')}`;
    case 'Draw': return 'Draw';
    default: return JSON.stringify(outcome);
  }
}

el('join').addEventListener('click', () => {
  const roomId = field('room-id').value.trim().toUpperCase();
  if (!roomId) {
    log('Enter a room code', true);
    return;
  }
  client = new TurnClient({
    roomId,
    serverUrl: field('server-url').value.trim(),
    name: field('name').value.trim() || undefined,
    // Per-tab storage so several tabs can play as different players.
    storage: sessionStorage,
  });

  client.on('status', (status) => { log(`status: ${status}`); renderControls(); });
  client.on('joined', ({ playerId }) => { log(`joined as ${playerId}`); renderPlayers(); });
  client.on('players', () => { renderPlayers(); renderControls(); });
  client.on('state', (view) => {
    el('view').textContent = JSON.stringify(view, null, 2);
    renderControls();
  });
  client.on('rejected', ({ reason }) => log(`rejected: ${reason}`, true));
  client.on('error', ({ message }) => log(`error: ${message}`, true));
  client.on('ended', (outcome) => {
    el('outcome').hidden = false;
    el('outcome').textContent = describeOutcome(outcome);
    log(describeOutcome(outcome));
    renderControls();
  });
  client.on('closed', ({ reason, message }) => {
    log(`closed: ${reason}${message ? ` (${message})` : ''}`, reason !== 'user');
    renderControls();
  });

  el('view').textContent = 'No game state yet.';
  el('outcome').hidden = true;
  client.connect();
});

el('close').addEventListener('click', () => client?.close());
el('new-seat').addEventListener('click', () => {
  const roomId = field('room-id').value.trim().toUpperCase();
  if (!roomId) return;
  new TurnClient({ roomId, serverUrl: field('server-url').value.trim(), storage: sessionStorage })
    .forgetSeat();
  log(`Forgot seat for ${roomId}; next join takes a new seat`);
});
el('start').addEventListener('click', () => client?.start());
el('leave').addEventListener('click', () => client?.leave());
el('act').addEventListener('click', () => {
  let payload;
  try {
    payload = JSON.parse(field('payload').value);
  } catch (err) {
    log(`Payload is not valid JSON: ${errorText(err)}`, true);
    return;
  }
  client?.act(payload);
});

renderControls();
