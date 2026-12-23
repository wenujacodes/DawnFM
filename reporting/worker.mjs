// Write-only public API. Read the monthly view and feedback in the private D1 console.
const counters = ["ytm_starts", "ytm_failures", "spotify_starts", "spotify_failures", "unexpected_exits"];
const fields = ["month", "nonce", "version", "os", "arch", ...counters];

function valid(r) {
  return r && typeof r === "object" && Object.keys(r).length === fields.length
    && fields.every(k => Object.hasOwn(r, k))
    && typeof r.month === "string" && /^\d{4}-(0[1-9]|1[012])$/.test(r.month)
    && typeof r.nonce === "string" && /^[a-f0-9]{8}-[a-f0-9]{4}-4[a-f0-9]{3}-[89ab][a-f0-9]{3}-[a-f0-9]{12}$/.test(r.nonce)
    && typeof r.version === "string" && /^\d{1,4}\.\d{1,4}\.\d{1,4}$/.test(r.version)
    && ["macos", "windows", "linux"].includes(r.os)
    && ["x86_64", "aarch64"].includes(r.arch)
    && counters.every(k => Number.isSafeInteger(r[k]) && r[k] >= 0 && r[k] <= 100000);
}

const form = `<!doctype html><html lang="en"><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Dawn FM · Feedback</title>
<style>body{color-scheme:dark;background:#131317;color:#fafafa;font:1rem/1.5 system-ui;margin:10vh auto;padding:1rem;max-width:32rem}
textarea,button{font:inherit;border-radius:1rem;padding:.8rem 1rem}textarea{display:block;width:100%;box-sizing:border-box;margin:1rem 0;background:#202027}
button{background:#ffb398;color:#191419;border:0;cursor:pointer}p{color:#ccc}</style>
<main><strong>Dawn FM</strong><h1>Send private feedback</h1>
<p>Only the Dawn FM maintainer receives your message. No account needed. Stored on Cloudflare for up to 30 days.
Please leave out personal details, logs, passwords and tokens.</p>
<form method="post" action="/feedback"><label>What should we improve?
<textarea required maxlength="1500" rows="7" name="message"></textarea></label>
<button>Send feedback</button></form></main></html>`;

async function handle(req, db) {
  const url = new URL(req.url);
  const read = req.method === "GET" || req.method === "HEAD";
  if (read && url.pathname === "/") return Response.redirect(`${url.origin}/feedback`, 302);
  if (read && url.pathname === "/feedback") {
    return new Response(req.method === "HEAD" ? null : form, { headers: {
      "content-type": "text/html; charset=utf-8", "referrer-policy": "same-origin",
      "content-security-policy": "default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'"
    } });
  }
  if (req.method !== "POST" || !["/monthly", "/feedback"].includes(url.pathname)) return new Response(null, { status: 404 });
  const len = Number(req.headers.get("content-length"));
  const monthly = url.pathname === "/monthly";
  if (!(len > 0 && len <= (monthly ? 1024 : 18000))) return new Response("Invalid size", { status: 413 });
  const type = req.headers.get("content-type")?.split(";")[0];
  if (monthly) {
    if (type !== "application/json") return new Response(null, { status: 415 });
    const r = await req.json().catch(() => null);
    if (!valid(r)) return new Response(null, { status: 400 });
    // Only completed months within the retention window. Retry with the same nonce is harmless.
    await db.prepare(`INSERT OR IGNORE INTO reports (${fields.join(",")})
      SELECT ${fields.map(() => "?").join(",")}
      WHERE ? BETWEEN strftime('%Y-%m','now','start of month','-3 months')
        AND strftime('%Y-%m','now','start of month','-1 month')`)
      .bind(...fields.map(k => r[k]), r.month).run();
    return new Response(null, { status: 204 });
  }
  if (type !== "application/x-www-form-urlencoded" || req.headers.get("origin") !== url.origin)
    return new Response(null, { status: 403 });
  const message = new URLSearchParams(await req.text()).get("message")?.trim();
  if (!message || message.length > 1500) return new Response("Enter 1–1500 characters.", { status: 400 });
  const result = await db.prepare(`INSERT INTO feedback(message) SELECT ?
    WHERE (SELECT count(*) FROM feedback WHERE day=date('now')) < 250`).bind(message).run();
  return result.meta.changes ? new Response("Thanks! Your feedback was sent. You can close this tab.")
    : new Response("Daily limit reached. Please try again tomorrow.", { status: 429 });
}

export default {
  async fetch(req, env) {
    try { return await handle(req, env.DB); }
    catch { return new Response("Unavailable. Please try again later.", { status: 503 }); }
  },
  async scheduled(_event, env) {
    await env.DB.batch([
      env.DB.prepare("DELETE FROM reports WHERE month < strftime('%Y-%m','now','start of month','-3 months')"),
      env.DB.prepare("DELETE FROM feedback WHERE day <= date('now','-30 days')")
    ]);
  }
};
