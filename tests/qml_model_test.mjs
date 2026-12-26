import test from "node:test"
import assert from "node:assert/strict"
import { readFileSync } from "node:fs"

// Model.js is a QML `.pragma library`; the pragma line is the only thing
// that is not JavaScript, so it is dropped and the functions are lifted out.
const source = readFileSync(new URL("../Model.js", import.meta.url), "utf8").replace(/^\.pragma library\s*$/m, "")
const names = [...source.matchAll(/^function (\w+)/gm)].map((m) => m[1])
const Model = new Function(`${source}\nreturn { ${names.join(", ")} }`)()

const entry = (over = {}) => ({
  providerId: "codex", providerName: "Codex", accountId: "main", accountLabel: "Main",
  email: "", plan: "Plus", active: true, canSwitch: false, canLaunch: true, iconId: "codex",
  limits: [{ label: "Session (5-hour)", percent: 0.4, resetsAt: "2026-12-27T00:00:00Z", usedLabel: "", ticks: [] }],
  balance: null, status: "ok", statusText: "", helpText: "", fetchedAtMs: 1, nextPollMs: 2, stale: false,
  ...over
})
const report = (entries) => JSON.stringify({ schemaVersion: 1, generatedAt: "2026-12-26T00:00:00Z", entries })

test("markup, control and bidi characters never survive sanitizeText", () => {
  const out = Model.sanitizeText("<img src=\"https://evil.example/t\">Plan\u202E\u0007\nB&amp;", 200)
  assert.doesNotMatch(out, /[<>&\u202e\u0007\n]/)
  assert.equal(Model.sanitizeText("x".repeat(500), 10).length, 10)
  assert.equal(Model.sanitizeText(null), "")
})

test("parseReport survives garbage and refuses a foreign schema", () => {
  for (const raw of ["", "not json", "null", "[]", "{}", JSON.stringify({ schemaVersion: 2, entries: [] })])
    assert.equal(Model.parseReport(raw).ok, false)
})

test("parseReport clamps numbers, sanitizes strings and caps collection sizes", () => {
  const hostile = entry({
    providerName: "<b>Evil</b>",
    helpText: "<img src=x>help",
    limits: Array.from({ length: 20 }, () => ({
      label: "Monthly", percent: 7, resetsAt: "x", usedLabel: "", ticks: Array.from({ length: 20 }, () => ({ label: "<i>t</i>", percent: -3 }))
    }))
  })
  const many = Array.from({ length: 100 }, (_, i) => entry({ accountId: "a" + i }))
  const parsed = Model.parseReport(report([hostile, ...many]))
  assert.equal(parsed.ok, true)
  assert.equal(parsed.entries.length, 64)
  const first = parsed.entries[0]
  assert.equal(first.providerName, "bEvil/b")
  assert.doesNotMatch(first.helpText, /[<>]/)
  assert.equal(first.limits.length, 8)
  assert.equal(first.limits[0].percent, 1)
  assert.equal(first.limits[0].ticks.length, 6)
  assert.equal(first.limits[0].ticks[0].percent, 0)
})

test("an entry with an unsafe id is dropped, an unknown status becomes unavailable", () => {
  const parsed = Model.parseReport(report([
    entry({ providerId: "../etc" }), entry({ accountId: "" }), entry({ status: "weird" })
  ]))
  assert.equal(parsed.entries.length, 1)
  assert.equal(parsed.entries[0].status, "unavailable")
})

test("formatCountdown is empty for a past or malformed time and picks the right shape", () => {
  const fmt = { days: (d, h) => `${d}d ${h}h`, hours: (h, m) => `${h}h ${m}m`, minutes: (m) => `${m}m` }
  const now = Date.parse("2026-12-26T00:00:00Z")
  assert.equal(Model.formatCountdown("2026-12-25T00:00:00Z", now, fmt), "")
  assert.equal(Model.formatCountdown("garbage", now, fmt), "")
  assert.equal(Model.formatCountdown("2026-12-26T00:30:00Z", now, fmt), "30m")
  assert.equal(Model.formatCountdown("2026-12-26T03:20:00Z", now, fmt), "3h 20m")
  assert.equal(Model.formatCountdown("2026-12-28T05:00:00Z", now, fmt), "2d 5h")
  assert.equal(Model.formatCountdown("2026-12-26T00:00:10Z", now, fmt), "1m")
})

test("only the accounts in use set the bar value and the alarm", () => {
  const spent = entry({ accountId: "b", active: false, limits: [{ label: "x", percent: 1, resetsAt: "", usedLabel: "", ticks: [] }] })
  const used = entry({ accountId: "a" })
  assert.equal(Model.bindingPercent([used, spent]), 0.4)
  assert.equal(Model.isAlarming([used, spent]), false)
  assert.equal(Model.isAlarming([entry({ limits: [{ label: "x", percent: 0.93, resetsAt: "", usedLabel: "", ticks: [] }] })]), true)
  assert.equal(Model.bindingPercent([spent]), -1)
  const paused = entry({ status: "paused", limits: [{ label: "x", percent: 0.99, resetsAt: "", usedLabel: "", ticks: [] }] })
  assert.equal(Model.isAlarming([paused]), false)
})

test("an empty key never alarms, a topped-up balance nearly gone does", () => {
  const empty = entry({ limits: [], balance: { remaining: 0, funded: 0, currency: "USD" }, statusText: "Out of credits" })
  assert.equal(Model.isAlarming([empty]), false)
  const low = entry({ limits: [], balance: { remaining: 0.5, funded: 10, currency: "USD" } })
  assert.equal(Model.isAlarming([low]), true)
  const healthy = entry({ limits: [], balance: { remaining: 5, funded: 10, currency: "USD" } })
  assert.equal(Model.isAlarming([healthy]), false)
})

test("money keeps its symbol and never goes negative", () => {
  assert.equal(Model.formatMoney(12.345, "USD"), "$12.35")
  assert.equal(Model.formatMoney(3, "CNY"), "¥3.00")
  assert.equal(Model.formatMoney(-1, "EUR"), "€0.00")
  assert.equal(Model.formatMoney(5, "XYZ"), "5.00 XYZ")
})

test("the keyboard cursor stays inside the rows", () => {
  const counts = [2, 1, 2]
  assert.deepEqual(Model.moveCursor(counts, 0, 1, 0, 1), { row: 1, col: 0 })
  assert.deepEqual(Model.moveCursor(counts, 0, 0, -1, 0), { row: 0, col: 0 })
  assert.deepEqual(Model.moveCursor(counts, 2, 1, 1, 0), { row: 2, col: 1 })
  assert.deepEqual(Model.moveCursor(counts, 2, 1, 0, 5), { row: 2, col: 1 })
  assert.deepEqual(Model.moveCursor([], 3, 3, 1, 1), { row: 0, col: 0 })
})

test("paceFor measures fixed windows and ignores months, extremes and early windows", () => {
  const HOUR = 3600 * 1000
  const now = Date.parse("2026-12-26T12:00:00Z")
  const win = (label, percent, remainingMs) => ({
    label,
    percent,
    resetsAt: new Date(now + remainingMs).toISOString(),
  })
  // 60% used after 1 hour of a 5-hour session => 3x pace, runs out in 40m
  const fast = Model.paceFor(win("Session (5-hour)", 0.6, 4 * HOUR), now)
  assert.equal(fast.early, true)
  assert.equal(fast.ratio.toFixed(1), "3.0")
  assert.equal(Math.round(fast.runsOutMs / 60000), 40)

  // 10% used halfway through a 7-day window => within pace
  const calm = Model.paceFor(win("Weekly (7-day)", 0.1, 3.5 * 24 * HOUR), now)
  assert.equal(calm.early, false)
  assert.equal(calm.ratio.toFixed(1), "0.2")

  assert.equal(Model.paceFor(win("Session (5-hour)", 0.5, 4.9 * HOUR), now), null) // <5% elapsed
  assert.equal(Model.paceFor(win("Session (5-hour)", 0, 2 * HOUR), now), null)
  assert.equal(Model.paceFor(win("Session (5-hour)", 1, 2 * HOUR), now), null)
  assert.equal(Model.paceFor(win("Monthly", 0.5, 10 * 24 * HOUR), now), null)
  assert.equal(Model.paceFor(win("Session (5-hour)", 0.5, 6 * HOUR), now), null) // reset > span
  const fmt = { days: (d, h) => `${d}d ${h}h`, hours: (h, m) => `${h}h ${m}m`, minutes: (m) => `${m}m` }
  assert.equal(Model.formatDurationMs(fast.runsOutMs, fmt), "40m")
})
