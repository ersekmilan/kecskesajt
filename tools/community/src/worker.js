// Community launcher configs for WinMac: a Cloudflare Worker over one D1 database.
//
//   GET    /v1/configs?sort=match|preferred|new&chip=M5 Pro&ram=24&family=10&limit=&offset=&mine=1
//   GET    /v1/configs/:id
//   POST   /v1/configs                 upload (JSON body, see validate.js)
//   DELETE /v1/configs/:id             the uploader removes their own config
//   PUT    /v1/configs/:id/prefer      prefer once per install; DELETE takes it back
//   POST   /v1/configs/:id/report      hides a config once enough installs report it
//   POST   /v1/admin/configs/:id       { hidden?, verified? } with Authorization: Bearer ADMIN_KEY
//   GET    /v1/admin/reported          configs with reports, hidden ones included
//
// Players are anonymous: the launcher sends a random install id (X-WinMac-Install). Only its SHA-256 is stored,
// and addresses only as an HMAC with the IP_SALT secret, to limit uploads and repeated prefers from one network.

import { validateConfig, blockedTerms, switchLine, INSTALL_ID } from "./validate.js";

const REPORTS_TO_HIDE = 5;
const UPLOADS_PER_DAY = { install: 5, ip: 15 };
const PREFERS_PER_IP_PER_CONFIG = 3;
const DAY = 86400;

const json = (body, status = 200, extra = {}) =>
  new Response(JSON.stringify(body), {
    status,
    headers: {
      "content-type": "application/json; charset=utf-8",
      "access-control-allow-origin": "*",
      "cache-control": "no-store",
      ...extra,
    },
  });
const fail = (status, error) => json({ error }, status);

async function sha256(text) {
  const digest = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(text));
  return [...new Uint8Array(digest)].map((b) => b.toString(16).padStart(2, "0")).join("");
}

async function hmac(secret, text) {
  const key = await crypto.subtle.importKey("raw", new TextEncoder().encode(secret), { name: "HMAC", hash: "SHA-256" }, false, ["sign"]);
  const sig = await crypto.subtle.sign("HMAC", key, new TextEncoder().encode(text));
  return [...new Uint8Array(sig)].map((b) => b.toString(16).padStart(2, "0")).join("").slice(0, 32);
}

function newId() {
  const alphabet = "abcdefghijkmnpqrstuvwxyz23456789";
  const bytes = crypto.getRandomValues(new Uint8Array(10));
  return "c_" + [...bytes].map((b) => alphabet[b % alphabet.length]).join("");
}

async function caller(request, env) {
  const raw = request.headers.get("x-winmac-install") ?? "";
  const install = INSTALL_ID.test(raw) ? await sha256(raw.toLowerCase()) : null;
  const ip = await hmac(env.IP_SALT ?? "dev-salt", request.headers.get("cf-connecting-ip") ?? "local");
  return { install, ip };
}

async function limited(env, ip) {
  if (!env.WRITE_LIMITER) return false;
  const { success } = await env.WRITE_LIMITER.limit({ key: ip });
  return !success;
}

function present(row, mineHash) {
  const switches = JSON.parse(row.switches);
  return {
    id: row.id,
    name: row.name,
    author: row.author,
    note: row.note,
    hardware: { chip: row.chip, family: row.family, ramGB: row.ram_gb, macos: row.macos },
    fps: row.fps,
    switches,
    line: switchLine(switches),
    prefers: row.prefers,
    verified: !!row.verified,
    createdAt: new Date(row.created_at * 1000).toISOString(),
    preferred: !!row.preferred,
    mine: mineHash !== null && row.owner === mineHash,
  };
}

async function list(url, env, who) {
  const p = url.searchParams;
  const sort = ["match", "preferred", "new"].includes(p.get("sort")) ? p.get("sort") : "preferred";
  const limit = Math.min(Math.max(parseInt(p.get("limit") ?? "50", 10) || 50, 1), 100);
  const offset = Math.min(Math.max(parseInt(p.get("offset") ?? "0", 10) || 0, 0), 5000);
  const chip = (p.get("chip") ?? "").replace(/^Apple /, "").slice(0, 20);
  const family = parseInt(p.get("family") ?? "", 10);
  const ram = parseInt(p.get("ram") ?? "", 10);

  const where = ["c.hidden = 0"];
  const args = [who.install ?? ""];
  if (p.get("mine") === "1") {
    if (!who.install) return json({ configs: [] });
    where.push("c.owner = ?");
    args.push(who.install);
  }
  if (p.get("onlyFamily") === "1" && Number.isInteger(family)) { where.push("(c.family = ? OR c.family IS NULL)"); args.push(family); }
  if (p.get("onlyRam") === "1" && Number.isInteger(ram)) { where.push("(c.ram_gb = ? OR c.ram_gb IS NULL)"); args.push(ram); }

  // "match": the same chip first, then the same GPU family, then sets for any Mac; memory breaks ties.
  let order = "c.prefers DESC, c.created_at DESC";
  let score = "0";
  const scoreArgs = [];
  if (sort === "new") order = "c.created_at DESC";
  if (sort === "match") {
    score = "(CASE WHEN c.chip = ? THEN 8 WHEN c.family = ? THEN 4 WHEN c.chip IS NULL THEN 2 ELSE 0 END)"
      + " + (CASE WHEN c.ram_gb = ? THEN 3 WHEN c.ram_gb IS NULL THEN 1 ELSE 0 END)";
    scoreArgs.push(chip, Number.isInteger(family) ? family : -1, Number.isInteger(ram) ? ram : -1);
    order = "score DESC, c.verified DESC, c.prefers DESC, c.created_at DESC";
  }
  const sql = `SELECT c.*, ${score} AS score,
      EXISTS(SELECT 1 FROM prefers p WHERE p.config_id = c.id AND p.owner = ?) AS preferred
    FROM configs c WHERE ${where.join(" AND ")} ORDER BY ${order} LIMIT ? OFFSET ?`;
  const { results } = await env.DB.prepare(sql).bind(...scoreArgs, ...args, limit, offset).all();
  return json({ sort, configs: results.map((r) => present(r, who.install)) });
}

async function one(env, id, who) {
  const row = await env.DB.prepare(
    `SELECT c.*, EXISTS(SELECT 1 FROM prefers p WHERE p.config_id = c.id AND p.owner = ?) AS preferred
     FROM configs c WHERE c.id = ? AND c.hidden = 0`).bind(who.install ?? "", id).first();
  return row ? json(present(row, who.install)) : fail(404, "no such config");
}

async function upload(request, env, who) {
  if (!who.install) return fail(400, "missing install id");
  if (await limited(env, who.ip)) return fail(429, "too many requests, try again in a minute");
  let body;
  try { body = await request.json(); } catch { return fail(400, "expected a JSON body"); }
  let c;
  try { c = validateConfig(body, blockedTerms(env.BLOCKED_TERMS)); } catch (e) { return fail(422, e.message); }

  const since = Math.floor(Date.now() / 1000) - DAY;
  const counts = await env.DB.prepare(
    `SELECT SUM(owner = ?) AS mine, SUM(ip = ?) AS net FROM configs WHERE created_at > ?`)
    .bind(who.install, who.ip, since).first();
  if ((counts?.mine ?? 0) >= UPLOADS_PER_DAY.install || (counts?.net ?? 0) >= UPLOADS_PER_DAY.ip) {
    return fail(429, "upload limit reached for today");
  }
  const switches = JSON.stringify(c.switches);
  const same = await env.DB.prepare(`SELECT id FROM configs WHERE owner = ? AND switches = ? AND hidden = 0`)
    .bind(who.install, switches).first();
  if (same) return fail(409, `you already shared these switches as ${same.id}`);

  const id = newId();
  await env.DB.prepare(
    `INSERT INTO configs (id, name, author, note, chip, family, ram_gb, macos, fps, switches, owner, ip, created_at)
     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`)
    .bind(id, c.name, c.author, c.note, c.chip, c.family, c.ramGB, c.macos, c.fps, switches, who.install, who.ip,
      Math.floor(Date.now() / 1000)).run();
  const created = await one(env, id, who);
  const out = await created.json();
  return json({ ...out, dropped: c.dropped }, 201);
}

async function remove(env, id, who) {
  if (!who.install) return fail(400, "missing install id");
  const r = await env.DB.prepare(`DELETE FROM configs WHERE id = ? AND owner = ?`).bind(id, who.install).run();
  if (!r.meta.changes) return fail(404, "no config of yours with this id");
  await env.DB.batch([
    env.DB.prepare(`DELETE FROM prefers WHERE config_id = ?`).bind(id),
    env.DB.prepare(`DELETE FROM reports WHERE config_id = ?`).bind(id),
  ]);
  return json({ deleted: id });
}

async function prefer(env, id, who, on) {
  if (!who.install) return fail(400, "missing install id");
  if (await limited(env, who.ip)) return fail(429, "too many requests, try again in a minute");
  const exists = await env.DB.prepare(`SELECT owner FROM configs WHERE id = ? AND hidden = 0`).bind(id).first();
  if (!exists) return fail(404, "no such config");
  if (on && exists.owner === who.install) return fail(403, "you cannot prefer your own config");
  if (on) {
    const net = await env.DB.prepare(`SELECT COUNT(*) AS n FROM prefers WHERE config_id = ? AND ip = ? AND owner != ?`)
      .bind(id, who.ip, who.install).first();
    if ((net?.n ?? 0) >= PREFERS_PER_IP_PER_CONFIG) return fail(429, "this network already preferred this config");
    await env.DB.prepare(`INSERT OR IGNORE INTO prefers (config_id, owner, ip, created_at) VALUES (?, ?, ?, ?)`)
      .bind(id, who.install, who.ip, Math.floor(Date.now() / 1000)).run();
  } else {
    await env.DB.prepare(`DELETE FROM prefers WHERE config_id = ? AND owner = ?`).bind(id, who.install).run();
  }
  const row = await env.DB.prepare(
    `UPDATE configs SET prefers = (SELECT COUNT(*) FROM prefers WHERE config_id = ?) WHERE id = ? RETURNING prefers`)
    .bind(id, id).first();
  return json({ id, prefers: row.prefers, preferred: on });
}

async function report(request, env, id, who) {
  if (!who.install) return fail(400, "missing install id");
  if (await limited(env, who.ip)) return fail(429, "too many requests, try again in a minute");
  let reason = "";
  try { reason = String((await request.json()).reason ?? "").slice(0, 200); } catch { /* no reason given */ }
  const exists = await env.DB.prepare(`SELECT 1 FROM configs WHERE id = ?`).bind(id).first();
  if (!exists) return fail(404, "no such config");
  await env.DB.prepare(`INSERT OR IGNORE INTO reports (config_id, owner, ip, reason, created_at) VALUES (?, ?, ?, ?, ?)`)
    .bind(id, who.install, who.ip, reason, Math.floor(Date.now() / 1000)).run();
  // Distinct networks count, so one person cannot hide a config alone; a verified config needs the maintainer.
  await env.DB.prepare(
    `UPDATE configs SET reports = (SELECT COUNT(DISTINCT ip) FROM reports WHERE config_id = ?),
       hidden = CASE WHEN verified = 0 AND (SELECT COUNT(DISTINCT ip) FROM reports WHERE config_id = ?) >= ? THEN 1 ELSE hidden END
     WHERE id = ?`).bind(id, id, REPORTS_TO_HIDE, id).run();
  return json({ id, reported: true });
}

function admin(request, env) {
  const auth = request.headers.get("authorization") ?? "";
  return env.ADMIN_KEY && auth === `Bearer ${env.ADMIN_KEY}`;
}

async function moderate(request, env, id) {
  let body;
  try { body = await request.json(); } catch { return fail(400, "expected a JSON body"); }
  const sets = [];
  const args = [];
  for (const field of ["hidden", "verified"]) {
    if (typeof body[field] === "boolean") { sets.push(`${field} = ?`); args.push(body[field] ? 1 : 0); }
  }
  if (!sets.length) return fail(400, "set hidden or verified");
  const r = await env.DB.prepare(`UPDATE configs SET ${sets.join(", ")} WHERE id = ?`).bind(...args, id).run();
  return r.meta.changes ? json({ id, ...body }) : fail(404, "no such config");
}

async function reported(env) {
  const { results } = await env.DB.prepare(
    `SELECT c.id, c.name, c.author, c.note, c.reports, c.hidden, c.verified,
       (SELECT GROUP_CONCAT(reason, ' | ') FROM reports r WHERE r.config_id = c.id) AS reasons
     FROM configs c WHERE c.reports > 0 OR c.hidden = 1 ORDER BY c.reports DESC LIMIT 200`).all();
  return json({ configs: results });
}

export default {
  async fetch(request, env) {
    const url = new URL(request.url);
    const path = url.pathname.replace(/\/+$/, "");
    if (request.method === "OPTIONS") {
      return new Response(null, {
        headers: {
          "access-control-allow-origin": "*",
          "access-control-allow-methods": "GET, POST, PUT, DELETE",
          "access-control-allow-headers": "content-type, x-winmac-install",
        },
      });
    }
    if (!path.startsWith("/v1/")) return env.ASSETS ? env.ASSETS.fetch(request) : fail(404, "not found");
    const who = await caller(request, env);
    const m = path.match(/^\/v1\/(admin\/)?configs(?:\/(c_[a-z0-9]{10}))?(?:\/(prefer|report))?$/);
    try {
      if (path === "/v1/admin/reported" && request.method === "GET") {
        return admin(request, env) ? reported(env) : fail(401, "admin key required");
      }
      if (!m) return fail(404, "not found");
      const [, isAdmin, id, action] = m;
      if (isAdmin) {
        if (!admin(request, env)) return fail(401, "admin key required");
        return id && request.method === "POST" && !action ? moderate(request, env, id) : fail(404, "not found");
      }
      if (!id && !action) {
        if (request.method === "GET") return list(url, env, who);
        if (request.method === "POST") return upload(request, env, who);
      } else if (id && !action) {
        if (request.method === "GET") return one(env, id, who);
        if (request.method === "DELETE") return remove(env, id, who);
      } else if (id && action === "prefer") {
        if (request.method === "PUT") return prefer(env, id, who, true);
        if (request.method === "DELETE") return prefer(env, id, who, false);
      } else if (id && action === "report" && request.method === "POST") {
        return report(request, env, id, who);
      }
      return fail(405, "method not allowed");
    } catch (e) {
      console.error(e);
      return fail(500, "server error");
    }
  },
};
