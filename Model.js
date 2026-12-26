.pragma library

// Everything here is pure: the panel feeds it text and gets values back, so
// `node --test` covers it without a shell.

var MAX_ENTRIES = 64
var MAX_LIMITS = 8
var MAX_TICKS = 6

function clamp(v, lo, hi) {
  v = Number(v)
  if (!isFinite(v)) return lo
  return Math.max(lo, Math.min(hi, v))
}

// Text from the network or a file never reaches a Text sink with markup,
// control characters or bidi overrides in it.
function sanitizeText(s, maxLen) {
  var limit = maxLen === undefined ? 200 : maxLen
  return String(s === undefined || s === null ? "" : s)
    .replace(/[\u0000-\u001f\u007f-\u009f]/g, " ")
    .replace(/[\u202a-\u202e\u2066-\u2069\u200e\u200f\u061c]/g, "")
    .replace(/[<>&]/g, "")
    .trim()
    .slice(0, limit)
}

function safeId(s) {
  var id = String(s === undefined || s === null ? "" : s)
  return /^[A-Za-z0-9._-]{1,64}$/.test(id) && id[0] !== "." ? id : ""
}

function parseTick(t) {
  if (!t || typeof t !== "object") return null
  return { label: sanitizeText(t.label, 32), percent: clamp(t.percent, 0, 1) }
}

function parseLimit(l) {
  if (!l || typeof l !== "object") return null
  var ticks = []
  var raw = Array.isArray(l.ticks) ? l.ticks.slice(0, MAX_TICKS) : []
  for (var i = 0; i < raw.length; i++) {
    var t = parseTick(raw[i])
    if (t) ticks.push(t)
  }
  return {
    label: sanitizeText(l.label, 48),
    percent: clamp(l.percent, 0, 1),
    resetsAt: sanitizeText(l.resetsAt, 40),
    usedLabel: sanitizeText(l.usedLabel, 40),
    ticks: ticks
  }
}

var STATUSES = ["ok", "stale", "paused", "auth_required", "unavailable"]

function parseEntry(e) {
  if (!e || typeof e !== "object") return null
  var limits = []
  var rawLimits = Array.isArray(e.limits) ? e.limits.slice(0, MAX_LIMITS) : []
  for (var i = 0; i < rawLimits.length; i++) {
    var l = parseLimit(rawLimits[i])
    if (l) limits.push(l)
  }
  var balance = null
  if (e.balance && typeof e.balance === "object" && isFinite(Number(e.balance.remaining))) {
    balance = {
      remaining: Math.max(0, Number(e.balance.remaining)),
      funded: Math.max(0, isFinite(Number(e.balance.funded)) ? Number(e.balance.funded) : 0),
      currency: sanitizeText(e.balance.currency, 8)
    }
  }
  var status = STATUSES.indexOf(e.status) >= 0 ? e.status : "unavailable"
  var providerId = safeId(e.providerId)
  var accountId = safeId(e.accountId)
  if (providerId === "" || accountId === "") return null
  return {
    id: providerId + "/" + accountId,
    providerId: providerId,
    providerName: sanitizeText(e.providerName, 32),
    accountId: accountId,
    accountLabel: sanitizeText(e.accountLabel, 48),
    email: sanitizeText(e.email, 96),
    plan: sanitizeText(e.plan, 32),
    active: e.active === true,
    canSwitch: e.canSwitch === true,
    canLaunch: e.canLaunch === true,
    iconId: safeId(e.iconId) || "custom",
    limits: limits,
    balance: balance,
    status: status,
    statusText: sanitizeText(e.statusText, 64),
    helpText: sanitizeText(e.helpText, 200),
    fetchedAtMs: Math.max(0, Number(e.fetchedAtMs) || 0),
    nextPollMs: Math.max(0, Number(e.nextPollMs) || 0),
    stale: e.stale === true
  }
}

// The report `quotum usage` prints. Never throws.
function parseReport(raw) {
  var doc
  try { doc = JSON.parse(String(raw || "")) } catch (err) { return { ok: false, generatedAt: "", entries: [] } }
  if (!doc || typeof doc !== "object" || doc.schemaVersion !== 1 || !Array.isArray(doc.entries))
    return { ok: false, generatedAt: "", entries: [] }
  var entries = []
  var rawEntries = doc.entries.slice(0, MAX_ENTRIES)
  for (var i = 0; i < rawEntries.length; i++) {
    var e = parseEntry(rawEntries[i])
    if (e) entries.push(e)
  }
  return { ok: true, generatedAt: sanitizeText(doc.generatedAt, 40), entries: entries }
}

function parseIso(iso) {
  var m = /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2}):(\d{2})(?:\.\d+)?(Z|[+-]\d{2}:\d{2})$/.exec(String(iso || ""))
  if (!m) return NaN
  var t = Date.parse(String(iso))
  return isFinite(t) ? t : NaN
}

// Milliseconds until a reset, 0 when it is unknown or already past.
function msUntil(iso, nowMs) {
  var t = parseIso(iso)
  if (!isFinite(t)) return 0
  return Math.max(0, t - nowMs)
}

// Formats a positive duration in milliseconds using translated shapes.
function formatDurationMs(ms, fmt) {
  if (!(ms > 0)) return ""
  var minutes = Math.max(1, Math.floor(ms / 60000))
  var hours = Math.floor(minutes / 60)
  var days = Math.floor(hours / 24)
  if (days > 0) return fmt.days(days, hours % 24)
  if (hours > 0) return fmt.hours(hours, minutes % 60)
  return fmt.minutes(minutes)
}

// `fmt` carries the translated shapes: days(d, h), hours(h, m), minutes(m).
function formatCountdown(iso, nowMs, fmt) {
  return formatDurationMs(msUntil(iso, nowMs), fmt)
}

// Fixed window lengths only; calendar months vary (28-31 days) and get no pace.
function windowSpanMs(label) {
  switch (String(label || "")) {
    case "Session (5-hour)":
    case "Rolling (5h)":
      return 5 * 3600 * 1000
    case "Weekly (7-day)":
      return 7 * 24 * 3600 * 1000
    default:
      return 0
  }
}

// Usage pace vs elapsed fraction of a fixed-length window. Null when unknown,
// unused, full, expired, or too early in the window (< 5% elapsed).
function paceFor(limit, nowMs) {
  var span = windowSpanMs(limit && limit.label)
  var remaining = msUntil(limit && limit.resetsAt, nowMs)
  if (!limit || !(span > 0) || !(remaining > 0) || remaining >= span) return null
  if (!(limit.percent > 0) || limit.percent >= 1) return null
  var elapsed = span - remaining
  var fraction = elapsed / span
  if (fraction < 0.05) return null
  return {
    fraction: fraction,
    ratio: limit.percent / fraction,
    runsOutMs: elapsed / limit.percent - elapsed,
    early: limit.percent > fraction
  }
}

function isLive(entry) {
  return entry.status === "ok" || entry.status === "stale"
}

// The fullest window among the accounts in use; -1 when there is none.
function bindingPercent(entries) {
  var top = -1
  for (var i = 0; i < entries.length; i++) {
    var e = entries[i]
    if (e.active !== true || !isLive(e)) continue
    for (var j = 0; j < e.limits.length; j++) top = Math.max(top, e.limits[j].percent)
  }
  return top
}

function isAlarming(entries) {
  for (var i = 0; i < entries.length; i++) {
    var e = entries[i]
    if (e.active !== true || !isLive(e)) continue
    for (var j = 0; j < e.limits.length; j++)
      if (e.limits[j].percent >= 0.9) return true
    // Only a balance that was topped up and is nearly gone is an alarm; a
    // key that never held credit says "out of credits" without anyone caring.
    if (e.balance && e.balance.funded > 0 && e.balance.remaining / e.balance.funded <= 0.1) return true
  }
  return false
}

var SYMBOLS = { USD: "$", CNY: "¥", EUR: "€", GBP: "£" }

function formatMoney(amount, currency) {
  var n = Math.max(0, Number(amount) || 0)
  var text = n.toFixed(2)
  var code = sanitizeText(currency, 8).toUpperCase()
  if (SYMBOLS[code]) return SYMBOLS[code] + text
  return code === "" ? text : text + " " + code
}

// Standard windows read in the user's language; anything else is shown as sent.
function labelKey(label) {
  switch (label) {
    case "Session (5-hour)": return "limitSession"
    case "Weekly (7-day)": return "limitWeekly"
    case "Monthly": return "limitMonthly"
    case "Rolling (5h)": return "limitRolling"
    case "Spend limit": return "limitSpend"
    case "Vibe monthly": return "limitVibeMonthly"
    case "API monthly": return "limitApiMonthly"
    case "Orb hours": return "limitOrbHours"
    case "Code Monthly": return "limitCodeMonthly"
    default: return ""
  }
}

// Keyboard cursor over rows of actions. Returns the new { row, col }.
function moveCursor(counts, row, col, dx, dy) {
  var n = counts.length
  if (n === 0) return { row: 0, col: 0 }
  row = clamp(row, 0, n - 1)
  if (dy !== 0) {
    row = clamp(row + dy, 0, n - 1)
    return { row: row, col: clamp(col, 0, Math.max(0, counts[row] - 1)) }
  }
  return { row: row, col: clamp(col + dx, 0, Math.max(0, counts[row] - 1)) }
}
