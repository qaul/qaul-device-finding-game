"use strict";

const byId = (id) => document.getElementById(id);
const plural = (count, word) => `${count} ${word}${count === 1 ? "" : "s"}`;
const calm = matchMedia("(prefers-reduced-motion: reduce)");

/** User id => list item */
const rows = new Map();

function element(tag, className, ...children) {
  const node = document.createElement(tag);
  node.className = className;
  node.append(...children);
  return node;
}

function avatar({ image, initials, color }) {
  const node = element("span", "avatar", initials);
  node.style.backgroundColor = color;
  node.setAttribute("aria-hidden", "true");
  if (image) {
    const picture = new Image();
    picture.alt = "";
    // the initials stay if the picture is broken
    picture.onload = () => node.replaceChildren(picture);
    picture.src = image;
  }
  return node;
}

function badge(bot) {
  const node = element("li", bot.completed ? "badge completed" : "badge", avatar(bot.avatar));
  node.title = bot.completed ? `${bot.name}: code word sent` : `${bot.name}: found`;
  node.setAttribute("aria-label", node.title);
  return node;
}

function fillRow(row, user) {
  const name = element("bdi", "name", user.name);
  const badges = element("ul", "badges", ...user.bots.map(badge));
  badges.setAttribute("aria-label", "Bots");
  const points = element("span", "points", String(user.points));
  points.setAttribute("aria-label", plural(user.points, "point"));
  row.replaceChildren(
    element("span", "rank", String(user.rank)),
    avatar(user.avatar),
    element("div", "player", name, badges),
    points,
  );
}

function render(board) {
  document.title = board.title;
  byId("title").textContent = board.title;
  byId("summary").textContent =
    `${plural(board.users.length, "player")}, ${plural(board.bot_count, "bot")} to discover`;
  byId("rules").textContent =
    `Finding a bot: ${plural(board.points.welcome_delivered, "point")}. ` +
    `Sending its code word back: ${plural(board.points.code_word_received, "point")} (✓).`;
  byId("rules").hidden = false;
  byId("empty").hidden = board.users.length > 0;

  const before = new Map([...rows].map(([id, row]) => [id, row.getBoundingClientRect().top]));
  const list = byId("users");
  const current = new Set();
  board.users.forEach((user, index) => {
    current.add(user.id);
    let row = rows.get(user.id);
    if (!row) {
      row = document.createElement("li");
      rows.set(user.id, row);
    }
    // only touch what changed, to not reload the avatars
    const content = JSON.stringify(user);
    if (row.content !== content) {
      row.content = content;
      fillRow(row, user);
    }
    if (list.children[index] !== row) list.insertBefore(row, list.children[index] ?? null);
  });
  for (const [id, row] of rows) {
    if (!current.has(id)) {
      row.remove();
      rows.delete(id);
    }
  }

  if (calm.matches) return;
  for (const [id, top] of before) {
    const row = rows.get(id);
    const distance = row ? top - row.getBoundingClientRect().top : 0;
    if (distance) {
      row.animate([{ transform: `translateY(${distance}px)` }, { transform: "none" }], {
        duration: 500,
        easing: "ease-out",
      });
    }
  }
}

let loading = false;
let again = false;

async function load() {
  if (loading) {
    again = true;
    return;
  }
  loading = true;
  try {
    do {
      again = false;
      const response = await fetch("/api/v1/leaderboard");
      if (!response.ok) throw new Error(`HTTP ${response.status}`);
      render(await response.json());
    } while (again);
  } catch (error) {
    console.error(error);
    setTimeout(load, 5000);
  } finally {
    loading = false;
  }
}

function listen() {
  const updates = new EventSource("/api/v1/updates");
  updates.onopen = () => (byId("offline").hidden = true);
  // sent on every (re-)connection too
  updates.onmessage = load;
  updates.onerror = () => {
    byId("offline").hidden = false;
    // browsers give up when a proxy answers with an error
    if (updates.readyState === EventSource.CLOSED) setTimeout(listen, 5000);
  };
}

listen();
