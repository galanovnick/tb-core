// Word Chaos web UI. Talks to the server only through the game-agnostic
// turn-client module. All rules live on the server; this file renders the
// view and turns clicks into actions (`Move` in games/chaos/src/rules.rs).

import { TurnApi, TurnClient } from '/client/turn-client.js';

const GAME_ID = 'chaos';
const NAME_KEY = 'chaos-name';
const THEME_KEY = 'chaos-theme';
const TAB_KEY = 'chaos-tab';
const TAB_CHANNEL = 'chaos-tabs';
const MAX_DISCARDS = 2;

/**
 * The game's per-player view (`ChaosView` in games/chaos/src/game.rs).
 * Player numbers index `players`, which is in turn order.
 * @typedef {{ letter: string } | 'double' | 'delete' | 'replace' | 'swap' | 'wild'} Card
 * @typedef {{ kind: 'move' } | { kind: 'claim_prompt', points: number }
 *   | { kind: 'prove_it', prover: number } | { kind: 'finished' }} Phase
 * @typedef {{ kind: string, player?: number, prover?: number, change?: string,
 *   chain?: string, word?: string, points?: number, discarded?: number }} GameEvent
 * @typedef {{
 *   language: string, language_name: string, min_word_len: number,
 *   letters: { letter: string, cards: number, bonus: boolean }[],
 *   players: { id: string, score: number, hand_size: number, active: boolean }[],
 *   you: number | null, hand: Card[], chain: string, pot: number, target: number,
 *   deck_size: number, discarded: number, phase: Phase, current: number,
 *   acting: number | null, your_turn: boolean, passes_in_row: number,
 *   gridlock_passes: number, final_turns_left: number | null,
 *   turn_deadline: number | null, log: GameEvent[],
 * }} View
 * @typedef {{ language: string, target: number | null, turn_seconds: number | null }} Settings
 * @typedef {{ card: number, letter: string | null, wild: boolean }} Source
 * A card chosen to supply a letter; a WILD needs `letter` before it is ready.
 * @typedef {{ mode: 'place', source: Source }
 *   | { mode: 'double', card: number, first: (Source & { pos: number }) | null, source: Source | null }
 *   | { mode: 'delete', card: number } | { mode: 'swap', card: number }
 *   | { mode: 'replace', card: number, source: Source | null }
 *   | { mode: 'discard', cards: number[] }} Selection
 */

const ACTIONS = {
  double: { label: 'Double', help: '2 letters' },
  delete: { label: 'Delete', help: 'remove 1' },
  replace: { label: 'Replace', help: 'change 1' },
  swap: { label: 'Swap', help: '2 neighbors' },
  wild: { label: 'Wild', help: 'any letter' },
};

/** @param {string} id */
const $ = (id) => /** @type {HTMLElement} */ (document.getElementById(id));
/** @param {string} id */
const input = (id) => /** @type {HTMLInputElement} */ ($(id));

/**
 * Create an element.
 * @param {string} tag
 * @param {Record<string, string>} [attrs] `class` and other attributes.
 * @param {(Node | string)[]} children
 */
function el(tag, attrs = {}, ...children) {
  const node = document.createElement(tag);
  for (const [key, value] of Object.entries(attrs)) node.setAttribute(key, value);
  node.append(...children);
  return node;
}

/**
 * A button that runs `onClick`.
 * @param {string} cls
 * @param {(Node | string)[]} children
 * @param {() => void} onClick
 */
function button(cls, children, onClick) {
  const node = el('button', { type: 'button', class: cls }, ...children);
  node.addEventListener('click', onClick);
  return node;
}

const api = new TurnApi();
/** @type {TurnClient | null} */
let client = null;
/** @type {Selection | null} */
let selection = null;
/** @type {ReturnType<typeof setInterval> | undefined} */
let clockTimer;

// ---- Theme ----------------------------------------------------------------

/** @param {'light' | 'dark'} theme */
function applyTheme(theme) {
  document.documentElement.dataset.theme = theme;
  $('theme').textContent = theme === 'dark' ? 'Light' : 'Dark';
  localStorage.setItem(THEME_KEY, theme);
}

// The inline script in index.html already picked the theme before the first
// paint; this only syncs the toggle button's label.
applyTheme(document.documentElement.dataset.theme === 'dark' ? 'dark' : 'light');
$('theme').addEventListener('click', () => {
  applyTheme(document.documentElement.dataset.theme === 'dark' ? 'light' : 'dark');
});

// ---- Screens --------------------------------------------------------------

/**
 * @param {string} [message]
 * @param {'error' | 'info'} [kind]
 */
function showNotice(message, kind = 'error') {
  $('notice').textContent = message ?? '';
  $('notice').hidden = !message;
  $('notice').classList.toggle('info', kind === 'info');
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
  selection = null;
  setRoomInUrl(null);
  $('match').hidden = true;
  $('lobby').hidden = false;
  $('create-panel').hidden = false;
  $('join-heading').hidden = false;
  $('invite-head').hidden = true;
  showNotice(notice);
}

/**
 * The page opened from an invite link: only the name, the room code and Join,
 * plus Back to the main page.
 * @param {string} roomId
 */
function showInvite(roomId) {
  showLobby();
  setRoomInUrl(roomId);
  input('room-code').value = roomId;
  $('create-panel').hidden = true;
  $('join-heading').hidden = true;
  $('invite-room').textContent = roomId;
  $('invite-head').hidden = false;
  (input('name').value.trim() ? $('join') : input('name')).focus();
}

/** @returns {string | null} */
function playerName() {
  const field = input('name');
  const name = field.value.trim();
  field.setAttribute('aria-invalid', name ? 'false' : 'true');
  if (!name) {
    field.focus();
    return null;
  }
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
  selection = null;
  showNotice();
  setRoomInUrl(roomId);
  $('lobby').hidden = true;
  $('match').hidden = false;
  $('room-label').textContent = roomId;
  $('settings-label').textContent = '';

  // One seat per tab, so several tabs can be several players.
  const current = new TurnClient({ roomId, name, storage: sessionStorage });
  client = current;
  current.on('status', () => render(current));
  current.on('joined', () => {
    const settings = /** @type {Settings} */ (current.settings);
    const target = settings?.target ? `First to ${settings.target}` : 'Standard target';
    const timer = settings?.turn_seconds ? `${settings.turn_seconds}s per turn` : 'No turn timer';
    $('settings-label').textContent = `${target}, ${timer}`;
    render(current);
  });
  current.on('players', () => render(current));
  current.on('state', () => {
    // Hand positions change after any move, so drop a half-made selection.
    selection = null;
    render(current);
  });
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
  clockTimer = setInterval(() => renderClock(current), 250);
}

$('create').addEventListener('click', async () => {
  const name = playerName();
  if (!name) return;
  const target = /** @type {HTMLSelectElement} */ ($('target')).value;
  const seconds = /** @type {HTMLSelectElement} */ ($('timer')).value;
  const settings = {
    target: target ? Number(target) : null,
    turn_seconds: seconds ? Number(seconds) : null,
  };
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

$('back').addEventListener('click', () => {
  input('room-code').value = '';
  showLobby();
});

$('start').addEventListener('click', () => {
  try {
    client?.start();
  } catch (err) {
    flashStatus(/** @type {Error} */ (err).message);
  }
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
  const copy = $('copy-link');
  try {
    await navigator.clipboard.writeText(window.location.href);
    copy.textContent = 'Link copied';
  } catch {
    copy.textContent = window.location.href;
  }
  setTimeout(() => { copy.textContent = 'Copy invite link'; }, 2000);
});

// ---- Actions --------------------------------------------------------------

/** @param {object} action */
function send(action) {
  selection = null;
  try {
    client?.act(action);
  } catch (err) {
    flashStatus(/** @type {Error} */ (err).message);
  }
  if (client) render(client);
}

/** @param {Card} card */
const isLetterSource = (card) => card === 'wild' || typeof card === 'object';

/**
 * @param {Card[]} hand
 * @param {number} index
 * @returns {Source}
 */
function sourceFrom(hand, index) {
  const card = hand[index];
  return typeof card === 'object'
    ? { card: index, letter: card.letter, wild: false }
    : { card: index, letter: null, wild: true };
}

/** @param {Source | null | undefined} source */
const ready = (source) => Boolean(source && source.letter);

/** The selection's letter source that still waits for a WILD letter, if any. */
function sourceAwaitingLetter() {
  if (!selection || selection.mode === 'delete' || selection.mode === 'swap' || selection.mode === 'discard') {
    return null;
  }
  const source = selection.source;
  return source && source.wild && !source.letter ? source : null;
}

/** Hand indices the current selection already uses. */
function usedCards() {
  if (!selection) return [];
  switch (selection.mode) {
    case 'place': return [selection.source.card];
    case 'double': return [selection.card, selection.first?.card, selection.source?.card]
      .filter((c) => c !== undefined);
    case 'replace': return [selection.card, selection.source?.card].filter((c) => c !== undefined);
    case 'delete':
    case 'swap': return [selection.card];
    case 'discard': return selection.cards;
    default: return [];
  }
}

/**
 * A click on a hand card during the move step.
 * @param {View} view
 * @param {number} index
 */
function clickCard(view, index) {
  const card = view.hand[index];
  if (selection?.mode === 'discard') {
    const cards = selection.cards;
    if (cards.includes(index)) cards.splice(cards.indexOf(index), 1);
    else if (cards.length < MAX_DISCARDS) cards.push(index);
    return;
  }
  // DOUBLE and REPLACE first take an action card, then a letter.
  const wantsLetter = (selection?.mode === 'double' || selection?.mode === 'replace')
    && !ready(selection.source) && !usedCards().includes(index);
  if (wantsLetter && selection && isLetterSource(card)
    && (selection.mode === 'double' || selection.mode === 'replace')) {
    selection.source = sourceFrom(view.hand, index);
    return;
  }
  if (usedCards().includes(index)) {
    selection = null;
    return;
  }
  if (isLetterSource(card)) {
    selection = { mode: 'place', source: sourceFrom(view.hand, index) };
    return;
  }
  switch (card) {
    case 'double': selection = { mode: 'double', card: index, first: null, source: null }; break;
    case 'replace': selection = { mode: 'replace', card: index, source: null }; break;
    case 'delete': selection = { mode: 'delete', card: index }; break;
    case 'swap': selection = { mode: 'swap', card: index }; break;
    default: break;
  }
}

/**
 * A click on the gap before Chain position `pos` (in the shown Chain).
 * @param {number} pos
 */
function clickGap(pos) {
  if (selection?.mode === 'place') {
    const { card, letter } = selection.source;
    send({ type: 'place', card, letter, pos });
  } else if (selection?.mode === 'double' && selection.source) {
    const placement = { card: selection.source.card, letter: selection.source.letter, pos };
    if (!selection.first) {
      selection.first = { ...selection.source, pos };
      selection.source = null;
    } else {
      const { card, letter, pos: firstPos } = selection.first;
      send({ type: 'double', card: selection.card, first: { card, letter, pos: firstPos }, second: placement });
    }
  }
}

/**
 * A click on the Chain letter at `pos`.
 * @param {number} pos
 */
function clickTile(pos) {
  if (!selection) return;
  switch (selection.mode) {
    case 'delete': send({ type: 'delete', card: selection.card, pos }); break;
    case 'swap': send({ type: 'swap', card: selection.card, pos }); break;
    case 'replace':
      if (selection.source && ready(selection.source)) {
        const { card, letter } = selection.source;
        send({ type: 'replace', card: selection.card, pos, with: { card, letter } });
      }
      break;
    default: break;
  }
}

$('pass').addEventListener('click', () => {
  selection = { mode: 'discard', cards: [] };
  if (client) render(client);
});

$('confirm-pass').addEventListener('click', () => {
  const discard = selection?.mode === 'discard' ? [...selection.cards] : [];
  send({ type: 'pass', discard });
});

$('cancel').addEventListener('click', () => {
  selection = null;
  if (client) render(client);
});

// ---- Rendering ------------------------------------------------------------

/**
 * Names to show for each seat id. Names need not be unique, so repeats get a
 * number in join order: "Ada", "Ada 2".
 * @param {TurnClient} current
 * @returns {Map<string, string>}
 */
function displayNames(current) {
  /** @type {Map<string, number>} */
  const seen = new Map();
  /** @type {Map<string, string>} */
  const labels = new Map();
  for (const player of current.players) {
    const key = player.name.trim().toLowerCase();
    const count = (seen.get(key) ?? 0) + 1;
    seen.set(key, count);
    labels.set(player.player_id, count > 1 ? `${player.name} ${count}` : player.name);
  }
  return labels;
}

/**
 * Display name for player number `index`.
 * @param {TurnClient} current
 * @param {View} view
 * @param {number | null | undefined} index
 */
function nameAt(current, view, index) {
  if (index === null || index === undefined) return '?';
  if (index === view.you) return 'You';
  const id = view.players[index]?.id;
  return (id && displayNames(current).get(id)) ?? id ?? '?';
}

/** @param {string} name */
const initial = (name) => (name.trim()[0] ?? '?').toUpperCase();

/**
 * @param {Card} card
 * @param {View} view
 */
function cardFace(card, view) {
  if (typeof card === 'object') {
    const bonus = view.letters.find((l) => l.letter === card.letter)?.bonus;
    return {
      cls: 'card letter',
      children: [
        el('span', { class: 'big' }, card.letter),
        ...(bonus ? [el('span', { class: 'bonus', title: 'Bonus letter: +1 point' }, '+1')] : []),
      ],
      label: `Letter ${card.letter}${bonus ? ', bonus' : ''}`,
    };
  }
  const info = ACTIONS[card];
  return {
    cls: `card action ${card}`,
    children: [el('span', {}, info.label), el('span', { class: 'small' }, info.help)],
    label: info.label,
  };
}

/** @param {string} message */
function flashStatus(message) {
  const status = $('status');
  status.textContent = message;
  status.dataset.flash = 'true';
  setTimeout(() => {
    delete status.dataset.flash;
    if (client) render(client);
  }, 2000);
}

/**
 * @param {TurnClient} current
 * @param {View | null} view
 */
function statusText(current, view) {
  if (current.status === 'connecting') return 'Connecting...';
  if (current.status === 'reconnecting') return 'Connection lost, reconnecting...';
  if (!view) return '';
  if (current.outcome || view.phase.kind === 'finished') return 'Game over.';
  const finalRound = view.final_turns_left !== null
    ? ` Final round: ${view.final_turns_left} turn${view.final_turns_left === 1 ? '' : 's'} left.`
    : '';
  const actor = nameAt(current, view, view.acting);
  switch (view.phase.kind) {
    case 'claim_prompt':
      return (view.your_turn ? 'You made a word!' : `${actor} made a word and is deciding.`) + finalRound;
    case 'prove_it':
      return (view.your_turn
        ? 'Gridlock! Name a longer word this Chain can still become.'
        : `Gridlock: ${actor} must prove the Chain is still a word.`) + finalRound;
    default:
      return (view.your_turn ? 'Your turn.' : `${actor}'s turn.`) + finalRound;
  }
}

/**
 * @param {View} view
 * @param {boolean} over
 */
function hintText(view, over) {
  if (over || !view.your_turn || view.phase.kind !== 'move') return '';
  if (!selection) return 'Pick a card: a letter to place it, an action card to use it. Or pass.';
  if (sourceAwaitingLetter()) return 'Choose the letter for your WILD.';
  switch (selection.mode) {
    case 'place': return 'Click a gap in the Chain to place the letter.';
    case 'double':
      if (!selection.source) {
        return selection.first ? 'Pick the second letter card.' : 'Pick the first letter card.';
      }
      return selection.first ? 'Click a gap for the second letter.' : 'Click a gap for the first letter.';
    case 'replace':
      return selection.source ? 'Click the Chain letter to replace.' : 'Pick the letter card to put in.';
    case 'delete': return 'Click the Chain letter to remove.';
    case 'swap': return 'Click a Chain letter to swap it with the letter on its right.';
    case 'discard':
      return `Pick up to ${MAX_DISCARDS} cards to discard (optional), then confirm.`;
    default: return '';
  }
}

/** @param {TurnClient} current */
function render(current) {
  if (client !== current) return;
  const view = /** @type {View | null} */ (current.view);
  const over = Boolean(current.outcome || view?.phase.kind === 'finished');

  $('waiting').hidden = Boolean(view);
  $('game').hidden = !view;
  if (!view) renderWaiting(current);
  else renderGame(current, view, over);

  renderResult(current, view);
  $('leave').hidden = over;
  $('new-game').hidden = !over;
  renderClock(current);
}

/** @param {TurnClient} current */
function renderWaiting(current) {
  const names = displayNames(current);
  const canKick = current.isHost && current.status === 'joined';
  $('roster').replaceChildren(...current.players.map((player) => {
    const me = player.player_id === current.playerId;
    const label = names.get(player.player_id) ?? player.name;
    const item = el(
      'li', {},
      el('span', { class: 'avatar' }, initial(player.name)),
      el('span', { class: 'roster-name' }, label + (me ? ' (you)' : '')),
    );
    if (canKick && !me) {
      const kick = button('outline secondary kick', ['Remove'], () => {
        try {
          current.kick(player.player_id);
        } catch (err) {
          flashStatus(/** @type {Error} */ (err).message);
        }
      });
      kick.setAttribute('aria-label', `Remove ${label} from the room`);
      item.append(kick);
    }
    return item;
  }));
  const count = current.players.length;
  const enough = count >= 3;
  const start = /** @type {HTMLButtonElement} */ ($('start'));
  start.hidden = !current.isHost;
  start.disabled = !enough || current.status !== 'joined';
  let text;
  if (current.status !== 'joined') text = statusText(current, null) || 'Joining...';
  else if (!enough) text = `Waiting for players: ${count} of at least 3. Share the invite link.`;
  else if (current.isHost) text = `${count} players are here. Start when everyone has joined (up to 6).`;
  else text = 'Waiting for the host to start the game.';
  $('waiting-text').textContent = text;
}

/**
 * @param {TurnClient} current
 * @param {View} view
 * @param {boolean} over
 */
function renderGame(current, view, over) {
  const myMove = view.your_turn && view.phase.kind === 'move' && !over && current.status === 'joined';
  if (!myMove && selection) selection = null;

  // Other players, in turn order starting after me.
  const count = view.players.length;
  const start = view.you === null ? 0 : view.you + 1;
  const others = Array.from({ length: count }, (_, i) => (start + i) % count)
    .filter((i) => i !== view.you);
  $('seats').replaceChildren(...others.map((index) => {
    const player = view.players[index];
    const name = nameAt(current, view, index);
    const acting = !over && view.acting === index;
    return el(
      'li', { class: `${acting ? 'acting' : ''} ${player.active ? '' : 'gone'}` },
      el('span', { class: `turn-flag ${acting ? '' : 'placeholder'}` }, 'Turn'),
      el('span', { class: 'avatar', title: name }, initial(name)),
      el('span', { class: 'seat-name' }, player.active ? name : `${name} (left)`),
      el('span', { class: 'seat-score' }, String(player.score)),
    );
  }));

  $('deck-count').textContent = String(view.deck_size);
  $('discard-count').textContent = `Discarded: ${view.discarded}`;
  $('pot').textContent = String(view.pot);
  $('round-info').textContent = view.phase.kind === 'claim_prompt'
    ? `Word worth ${view.phase.points}`
    : `Target ${view.target}`;

  renderChain(view, myMove);
  renderPrompt(current, view, over);

  if (!$('status').dataset.flash) $('status').textContent = statusText(current, view);

  $('my-flag').hidden = !(view.your_turn && !over);
  $('my-name').textContent = view.you === null ? 'Watching' : 'You';
  $('my-score').textContent = view.you === null ? '' : String(view.players[view.you].score);
  renderHand(view, myMove);

  const awaiting = myMove ? sourceAwaitingLetter() : null;
  $('wild-picker').hidden = !awaiting;
  $('wild-picker').replaceChildren(...(awaiting ? view.letters.map((info) => button(
    'outline', [info.letter],
    () => {
      awaiting.letter = info.letter;
      render(current);
    },
  )) : []));

  $('hint').textContent = hintText(view, over);
  const discarding = selection?.mode === 'discard';
  $('pass').hidden = !myMove || Boolean(selection);
  $('confirm-pass').hidden = !discarding;
  if (discarding) {
    const n = selection?.mode === 'discard' ? selection.cards.length : 0;
    $('confirm-pass').textContent = n ? `Pass and discard ${n}` : 'Pass without discarding';
  }
  $('cancel').hidden = !selection;

  $('log').replaceChildren(...[...view.log].reverse().map((event) => el('li', {}, eventText(current, view, event))));
}

/**
 * @param {View} view
 * @param {boolean} myMove
 */
function renderChain(view, myMove) {
  /** @type {{ letter: string, pending: boolean }[]} */
  const letters = [...view.chain].map((letter) => ({ letter, pending: false }));
  const s = myMove ? selection : null;
  if (s?.mode === 'double' && s.first) {
    letters.splice(s.first.pos, 0, { letter: s.first.letter ?? '?', pending: true });
  }
  const placing = (s?.mode === 'place' && ready(s.source))
    || (s?.mode === 'double' && ready(s.source));
  const pickTile = s?.mode === 'delete' || s?.mode === 'swap'
    || (s?.mode === 'replace' && ready(s.source));

  /** @type {Node[]} */
  const nodes = [];
  const gap = (/** @type {number} */ pos) => {
    const node = button('gap', [letters.length ? '+' : 'Start the Chain here'], () => {
      clickGap(pos);
      if (client) render(client);
    });
    if (letters.length) node.setAttribute('aria-label', `Insert at position ${pos + 1}`);
    return node;
  };
  letters.forEach((item, pos) => {
    if (placing) nodes.push(gap(pos));
    const clickable = pickTile && !item.pending && !(s?.mode === 'swap' && pos === letters.length - 1);
    const cls = `tile ${item.pending ? 'pending' : ''} ${s?.mode === 'delete' ? 'target-delete' : ''}`;
    nodes.push(clickable
      ? button(cls, [item.letter], () => {
        clickTile(pos);
        if (client) render(client);
      })
      : el('span', { class: cls }, item.letter));
  });
  if (placing) nodes.push(gap(letters.length));
  if (!nodes.length) nodes.push(el('span', { class: 'chain-empty' }, 'The Chain is empty.'));
  $('chain').replaceChildren(...nodes);
}

/**
 * The claim decision or Prove It form, for the player who must act.
 * @param {TurnClient} current
 * @param {View} view
 * @param {boolean} over
 */
function renderPrompt(current, view, over) {
  const prompt = $('prompt');
  const mine = view.your_turn && !over && current.status === 'joined';
  // Rebuild only when the question changes, so typing is not wiped.
  const key = mine ? `${view.phase.kind}:${view.chain}` : '';
  if (key === prompt.dataset.key) return;
  prompt.dataset.key = key;
  if (mine && view.phase.kind === 'claim_prompt') {
    prompt.replaceChildren(
      el('p', {}, el('strong', {}, view.chain), ' is a word.'),
      el(
        'div', { class: 'buttons' },
        button('', [`Claim ${view.phase.points} points`], () => send({ type: 'claim' })),
        button('secondary', ['Leave it'], () => send({ type: 'leave' })),
      ),
      el('small', { class: 'muted' }, 'Leaving it adds 1 to the Pot. The next player must turn it into a different word to score.'),
    );
    prompt.hidden = false;
  } else if (mine && view.phase.kind === 'prove_it') {
    const word = el('input', {
      type: 'text', placeholder: 'A longer word', autocomplete: 'off', 'aria-label': 'Your word',
    });
    const form = el(
      'form', {},
      word,
      el('button', { type: 'submit' }, 'Prove it'),
      button('outline secondary', ['Give up'], () => send({ type: 'give_up' })),
    );
    form.addEventListener('submit', (event) => {
      event.preventDefault();
      const value = /** @type {HTMLInputElement} */ (word).value.trim();
      if (value) send({ type: 'prove', word: value });
    });
    prompt.replaceChildren(
      form,
      el('small', { class: 'muted' }, `Name a word longer than ${view.chain} that it can become by adding letters only. +2 if you can, -2 and the Pot is lost if you give up.`),
    );
    prompt.hidden = false;
    word.focus();
  } else {
    prompt.hidden = true;
    prompt.replaceChildren();
  }
}

/**
 * @param {View} view
 * @param {boolean} myMove
 */
function renderHand(view, myMove) {
  const used = myMove ? usedCards() : [];
  const discarding = selection?.mode === 'discard';
  $('hand').replaceChildren(...view.hand.map((card, index) => {
    const face = cardFace(card, view);
    const marked = used.includes(index);
    const cls = `${face.cls} ${marked ? (discarding ? 'discard' : 'selected') : ''}`;
    const node = button(cls, face.children, () => {
      clickCard(view, index);
      if (client) render(client);
    });
    node.setAttribute('aria-label', face.label);
    node.setAttribute('aria-pressed', marked ? 'true' : 'false');
    /** @type {HTMLButtonElement} */ (node).disabled = !myMove;
    return node;
  }));
}

/**
 * @param {TurnClient} current
 * @param {View} view
 * @param {GameEvent} event
 */
function eventText(current, view, event) {
  const who = nameAt(current, view, event.player);
  switch (event.kind) {
    case 'changed': {
      const verb = event.change === 'place' ? 'placed a letter' : `played ${event.change?.toUpperCase()}`;
      return `${who} ${verb}: ${event.chain}`;
    }
    case 'passed':
      return event.discarded ? `${who} passed and discarded ${event.discarded}` : `${who} passed`;
    case 'claimed': return `${who} claimed ${event.word} for ${event.points} points`;
    case 'left_word': return `${who} left ${event.word} unclaimed`;
    case 'gridlock': return `Gridlock on ${event.chain}: ${nameAt(current, view, event.prover)} must prove it`;
    case 'proved': return `${who} proved it with ${event.word} (+2)`;
    case 'proof_failed': return `${who} could not prove ${event.chain} (-2, Pot lost)`;
    case 'chain_dropped': return `${event.chain} was cleared`;
    case 'forfeited': return `${who} left the game`;
    case 'final_round': return 'The draw pile is empty: final round';
    default: return event.kind;
  }
}

/**
 * @param {TurnClient} current
 * @param {View | null} view
 */
function renderResult(current, view) {
  const outcome = current.outcome;
  $('result').hidden = !outcome;
  if (!outcome) return;
  const standings = outcome.type === 'Ranked' ? outcome.data : [];
  const nameOf = (/** @type {string} */ id) => {
    const index = view?.players.findIndex((p) => p.id === id) ?? -1;
    if (view && index >= 0) return nameAt(current, view, index);
    return displayNames(current).get(id) ?? id;
  };
  if (!standings.length && outcome.type === 'Winner') {
    const winner = nameOf(outcome.data);
    const text = winner === 'You' ? 'You win: everyone else left.' : `${winner} wins: everyone else left.`;
    $('standings').replaceChildren(el('li', {}, text));
    return;
  }
  $('standings').replaceChildren(...standings.map((s) => el(
    'li', { value: String(s.rank) },
    `${nameOf(s.player_id)}: ${s.score ?? 0} points`,
  )));
}

/** @param {TurnClient} current */
function renderClock(current) {
  if (client !== current) return;
  const view = /** @type {View | null} */ (current.view);
  const settings = /** @type {Settings | null} */ (current.settings);
  const clock = /** @type {HTMLProgressElement} */ ($('clock'));
  const over = current.outcome || view?.phase.kind === 'finished';
  const deadline = over ? null : view?.turn_deadline;
  if (!view || !deadline || !settings?.turn_seconds) {
    clock.hidden = true;
    return;
  }
  const remainingMs = Math.max(0, deadline - current.serverNow());
  clock.hidden = false;
  clock.max = settings.turn_seconds * 1000;
  clock.value = remainingMs;
  if (!$('status').dataset.flash) {
    $('status').textContent = `${statusText(current, view)} (${Math.ceil(remainingMs / 1000)}s)`;
  }
}

// ---- Start ----------------------------------------------------------------

/** A random id; `crypto.randomUUID` needs a secure context (https or localhost). */
function randomId() {
  return globalThis.crypto?.randomUUID?.() ?? `${Date.now()}-${Math.random().toString(36).slice(2)}`;
}

/**
 * Seat tokens live in sessionStorage, one seat per tab. But a tab opened from
 * another tab (or duplicated) starts with a copy of that tab's
 * sessionStorage, and two tabs holding the same token fight over one seat.
 * Each tab keeps an id; if another open tab answers to the same id, this tab
 * is a copy: it takes a new id and drops the copied seat for `roomId`.
 * @param {string | null} roomId
 */
async function claimTabIdentity(roomId) {
  if (!('BroadcastChannel' in globalThis)) return;
  const channel = new BroadcastChannel(TAB_CHANNEL);
  let id = sessionStorage.getItem(TAB_KEY) ?? randomId();
  sessionStorage.setItem(TAB_KEY, id);
  const copied = await new Promise((resolve) => {
    const timer = setTimeout(() => resolve(false), 250);
    channel.onmessage = (event) => {
      if (event.data?.type === 'taken' && event.data.id === id) {
        clearTimeout(timer);
        resolve(true);
      }
    };
    channel.postMessage({ type: 'hello', id });
  });
  if (copied) {
    id = randomId();
    sessionStorage.setItem(TAB_KEY, id);
    if (roomId) new TurnClient({ roomId, storage: sessionStorage }).forgetSeat();
  }
  // Answer tabs that start later with a copy of this tab's id.
  channel.onmessage = (event) => {
    if (event.data?.type === 'hello' && event.data.id === id) {
      channel.postMessage({ type: 'taken', id });
    }
  };
}

const roomFromUrl = new URL(window.location.href).searchParams.get('room')?.toUpperCase() ?? null;
await claimTabIdentity(roomFromUrl);

input('name').value = sessionStorage.getItem(NAME_KEY) ?? localStorage.getItem(NAME_KEY) ?? '';
if (roomFromUrl) {
  input('room-code').value = roomFromUrl;
  const name = input('name').value.trim();
  // Rejoin on its own only a seat this tab already holds (a reload). A new
  // tab must press Join, so it never takes a second seat by accident.
  const hasSeat = new TurnClient({ roomId: roomFromUrl, storage: sessionStorage }).hasSeat;
  if (name && hasSeat) enterRoom(roomFromUrl, name);
  else showInvite(roomFromUrl);
}
