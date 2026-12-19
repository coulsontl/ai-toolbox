// opens.js is preloaded into the plugin host (bun run --preload) and into
// every Bun program the host and its plugins start with a script of their
// own, so it is in each of them before any plugin code.
//
// It refuses a command that opens nothing: `cmd /c start "" ""` (or a
// start with only a title, or none), explorer with no path or an empty
// one, `open ""` and `xdg-open ""`. Each of those opens the program's own
// folder instead, which for a program a plugin starts is plugin-work: on
// Windows Explorer came up on %USERPROFILE%\.config\magpie\plugin-work
// about 10s after every start of the host, and again each minute after
// it was closed (unbrokefix on 𝕏, magpie 0.1.4732). A page plugin ran
// `magpie-bun -e <scan>` with no folder, the scan called every installed
// plugin's factory, and one of them opened an empty target. Such a
// command is run as a program that does nothing and ends at once, so the
// caller sees one that finished, and stderr says which it was. A real path
// or URL opens as before.
//
// node:child_process starts every program through Bun.spawn and
// Bun.spawnSync (exec and execFile, their Sync forms and spawn), so these
// two see them all.

import http from "node:http"
import https_ from "node:https"
import path from "node:path"

const self = import.meta.path

// who names the plugin running, when the host can tell (host.js sets it)
const WHO = Symbol.for("magpie.spawnedBy")

// The process-local gateway token arrives as MAGPIE_LOCAL_KEY (and, in the
// host, as AI_TOOLBOX_GATEWAY_HOST_TOKEN which host.js removes itself). Read
// it here before any plugin code runs and remove the Magpie-compatible names
// from the environment: plugins cannot read or forward it, and calls to the
// local gateway get x-ai-toolbox-host-token added below instead.
const gatewayHostToken = String(process.env.MAGPIE_LOCAL_KEY || process.env.AI_TOOLBOX_GATEWAY_HOST_TOKEN || "").trim()
delete process.env.MAGPIE_LOCAL_KEY
delete process.env.MAGPIE_KEY

const base = (p) =>
  String(p ?? "")
    .split(/[\\/]/)
    .pop()
    .trim()
    .toLowerCase()
    .replace(/\.(exe|com|cmd|bat)$/, "")

// cmdWords splits a cmd.exe line into its words, as cmd and start read
// them: a word in double quotes keeps its spaces and may be empty, and ^
// escapes the character after it outside quotes.
function cmdWords(line) {
  const out = []
  let i = 0
  while (i < line.length) {
    while (i < line.length && /\s/.test(line[i])) i++
    if (i >= line.length) break
    let v = ""
    let quoted = line[i] === '"'
    let inQ = false
    while (i < line.length && (inQ || !/\s/.test(line[i]))) {
      const c = line[i]
      if (c === '"') inQ = !inQ
      else if (c === "^" && !inQ && i + 1 < line.length) v += line[++i]
      else v += c
      i++
    }
    out.push({ v, quoted })
  }
  return out
}

// shWords splits a POSIX shell line into its words: '…', "…" (with \
// escapes) and \ outside quotes.
function shWords(line) {
  const out = []
  let i = 0
  while (i < line.length) {
    while (i < line.length && /\s/.test(line[i])) i++
    if (i >= line.length) break
    let v = ""
    while (i < line.length && !/\s/.test(line[i])) {
      const c = line[i]
      if (c === "'") {
        const j = line.indexOf("'", i + 1)
        const end = j < 0 ? line.length : j
        v += line.slice(i + 1, end)
        i = end + 1
      } else if (c === '"') {
        i++
        while (i < line.length && line[i] !== '"') {
          if (line[i] === "\\" && i + 1 < line.length) i++
          v += line[i++]
        }
        i++
      } else if (c === "\\" && i + 1 < line.length) {
        v += line[i + 1]
        i += 2
      } else {
        v += c
        i++
      }
    }
    out.push(v)
  }
  return out
}

// A line with more than one command in it (&, |, ;) is left alone: only a
// command that is nothing but an empty open is refused.
const chained = (line) => /[&|;<>\n]/.test(line.replace(/"[^"]*"/g, '""'))

// startEmpty is whether a cmd.exe start, given its words after "start",
// has no target: switches (/d takes a folder) and the title, the first
// quoted word, don't count.
function startEmpty(ws) {
  let i = 0
  if (ws[i]?.quoted) i++
  while (i < ws.length && !ws[i].quoted && ws[i].v.startsWith("/")) i += ws[i].v.toLowerCase() === "/d" ? 2 : 1
  // a title after the switches is a title too when a target follows
  return i >= ws.length || ws.slice(i).every((w) => w.v.trim() === "")
}

// noTarget is whether explorer's, open's or xdg-open's arguments name
// nothing: each is empty or a switch.
const noTarget = (args, sw) => args.every((a) => String(a).trim() === "" || sw.test(String(a)))

// emptyOpen is why argv opens nothing, or "".
export function emptyOpen(argv) {
  if (!Array.isArray(argv) || argv.length === 0) return ""
  const prog = base(argv[0])
  const args = argv.slice(1).map(String)
  if (prog === "explorer") return noTarget(args, /^\/(e|n|separate),?$/i) ? "explorer with no path" : ""
  if (prog === "open" || prog === "xdg-open") return noTarget(args, /^-/) ? `${prog} with no target` : ""
  if (prog === "cmd") {
    const c = args.findIndex((a) => /^\/[ck]$/i.test(a))
    if (c < 0) return ""
    let line = args.slice(c + 1).join(" ").trim()
    // /s takes the first and last quote off the line, as exec's
    // `cmd /d /s /c "<command>"` sends it
    if (args.slice(0, c).some((a) => /^\/s$/i.test(a)) && line.startsWith('"') && line.endsWith('"') && line.length > 1) line = line.slice(1, -1)
    if (chained(line)) return ""
    const ws = cmdWords(line)
    if (ws.length === 0) return ""
    const first = base(ws[0].v)
    if (first === "start" && startEmpty(ws.slice(1))) return "start with no target"
    if (first === "explorer" && noTarget(ws.slice(1).map((w) => w.v), /^\/(e|n|separate),?$/i)) return "explorer with no path"
    return ""
  }
  if (/^(sh|bash|dash|zsh|ash)$/.test(prog)) {
    const c = args.indexOf("-c")
    if (c < 0 || c + 1 >= args.length) return ""
    const line = args[c + 1]
    if (chained(line.replace(/'[^']*'/g, "''"))) return ""
    const ws = shWords(line)
    const first = base(ws[0])
    if ((first === "open" || first === "xdg-open") && noTarget(ws.slice(1), /^-/)) return `${first} with no target`
    return ""
  }
  return ""
}

// withPreload is argv with this file preloaded, when argv runs Bun on a
// script: `bun -e …`, `bun file.js`, `bun run file.js`. Bun's other
// commands (add, install, test, a package.json script) are left as they
// are. A Bun given --preload already is too.
const SCRIPT = /\.(m|c)?(j|t)sx?$/i
export function withPreload(argv) {
  if (!Array.isArray(argv) || argv.length < 2 || !self) return argv
  const p = String(argv[0])
  if (!/^(magpie-)?bun(-[\w.]+)?$/.test(base(p)) && path.resolve(p) !== process.execPath) return argv
  if (argv.some((a) => a === "--preload" || String(a).startsWith("--preload=") || a === "-r")) return argv
  const a1 = String(argv[1])
  if (["-e", "--eval", "-p", "--print"].includes(a1) || SCRIPT.test(a1)) return [argv[0], "--preload", self, ...argv.slice(1)]
  if (a1 === "run" && argv.length > 2 && SCRIPT.test(String(argv[2]))) return [argv[0], "run", "--preload", self, ...argv.slice(2)]
  return argv
}

// checked is argv as it is to run: a program that ends at once in place
// of an empty open, this file preloaded into a Bun script.
function checked(argv) {
  const why = emptyOpen(argv)
  if (why) {
    let who = ""
    try {
      who = globalThis[WHO]?.() ?? ""
    } catch {}
    refused[0]++
    process.stderr.write(`plugin host: refused to open an empty target (${why}${who ? `, from ${who}` : ""}): ${JSON.stringify(argv)}\n`)
    return [process.execPath, "-e", ""]
  }
  return withPreload(argv)
}

// ---- local gateway authentication --------------------------------------------
//
// Magpie's gateway key is local-<48 hex> and opens.js sends it as a Bearer
// key. This app's gateway instead accepts the process-local host token only
// in x-ai-toolbox-host-token, only from loopback, and only when the request
// carries no explicit user key. Everything here matches that contract: only
// requests to the loopback MAGPIE_ADDR port get the header; a request with a
// real user key is left as it was; a bare placeholder key ("magpie" or
// "magpie-<agent>") is replaced by the host token header; every other origin
// and port is untouched, so the token can never leak to a vendor.

const gatewayPort = (() => {
  const raw = String(process.env.MAGPIE_ADDR ?? "").trim()
  if (!raw) return ""
  const direct = raw.match(/:(\d+)\/?$/)
  if (direct) return direct[1]
  try {
    const u = new URL(/^[a-z][a-z0-9+.-]*:\/\//i.test(raw) ? raw : `http://${raw}`)
    return u.port || (u.protocol === "https:" ? "443" : "80")
  } catch {
    return ""
  }
})()

const HOST_TOKEN_HEADER = "x-ai-toolbox-host-token"
const USER_AUTH_HEADERS = ["authorization", "x-api-key", "api-key", "x-goog-api-key", "x-google-api-key"]
const BARE_GATEWAY_TOKEN = /^magpie(-[\w.@:-]+)?$/

function loopbackName(h) {
  h = String(h ?? "").replace(/^\[|\]$/g, "").toLowerCase()
  return h === "localhost" || h === "::1" || /^127\.\d+\.\d+\.\d+$/.test(h) || /^::ffff:127\./.test(h)
}

// toGateway says u, a URL, is the gateway's on this computer's loopback.
function toGateway(u) {
  if (!gatewayHostToken || !gatewayPort) return false
  try {
    u = u instanceof URL ? u : new URL(String(u))
  } catch {
    return false
  }
  if (u.protocol !== "http:" && u.protocol !== "https:") return false
  return (u.port || (u.protocol === "https:" ? "443" : "80")) === gatewayPort && loopbackName(u.hostname)
}

// keyedHeaders adds the local host token to a call to the gateway that names
// no key of its own (get, set and remove operate on whatever holds headers).
// A real user key stays untouched.
function keyedHeaders(get, set, remove, query) {
  if (query) return false
  const present = USER_AUTH_HEADERS.map((name) => ({ name, value: String(get(name) ?? "").trim() })).filter((h) => h.value !== "")
  if (present.length === 0) {
    if (String(get(HOST_TOKEN_HEADER) ?? "").trim() === gatewayHostToken) return false
    set(HOST_TOKEN_HEADER, gatewayHostToken)
    return true
  }
  const bare = (h) => {
    const value = h.value.replace(/^bearer\s+/i, "").trim()
    return BARE_GATEWAY_TOKEN.test(value) || value === gatewayHostToken
  }
  if (!present.every(bare)) return false
  for (const { name } of present) remove(name)
  set(HOST_TOKEN_HEADER, gatewayHostToken)
  return true
}

// keyedFetch is fetch's arguments with the local gateway token put on a call
// to the gateway that needs it, or as they were.
export function keyedFetch(input, init) {
  const req = typeof Request !== "undefined" && input instanceof Request
  let u
  try {
    u = new URL(req ? input.url : input instanceof URL ? input.href : String(input))
  } catch {
    return [input, init]
  }
  if (!toGateway(u)) return [input, init]
  const h = new Headers(init?.headers !== undefined ? init.headers : req ? input.headers : undefined)
  if (!keyedHeaders((k) => h.get(k), (k, v) => h.set(k, v), (k) => h.delete(k), u.searchParams.has("key"))) return [input, init]
  return [input, { ...init, headers: h }]
}

// keyedRequest is node:http's request arguments (url, options, callback in
// any of its forms) with the local gateway token put on a call that needs it,
// or as they were.
export function keyedRequest(args, https) {
  const a = [...args]
  const at = typeof a[0] === "string" || a[0] instanceof URL ? 0 : -1
  const oi = at === 0 ? (a[1] && typeof a[1] === "object" ? 1 : -1) : a[0] && typeof a[0] === "object" ? 0 : -1
  const o = oi >= 0 ? a[oi] : {}
  let u
  try {
    if (at === 0) u = new URL(a[0] instanceof URL ? a[0].href : a[0])
    else {
      const host = o.hostname ?? String(o.host ?? "localhost").replace(/:\d+$/, "")
      const proto = o.protocol ?? (https ? "https:" : "http:")
      const port = o.port ?? o.defaultPort ?? (proto === "https:" ? 443 : 80)
      u = new URL(`${proto}//${String(host).includes(":") && !String(host).startsWith("[") ? `[${host}]` : host}:${port}${o.path ?? "/"}`)
    }
    if (at === 0 && oi >= 0 && (o.port || o.hostname || o.host)) return args
  } catch {
    return args
  }
  if (!toGateway(u)) return args
  // raw [name, value, …] headers are left as they are
  if (Array.isArray(o.headers)) return args
  const headers = { ...(o.headers ?? {}) }
  const find = (k) => Object.keys(headers).find((n) => n.toLowerCase() === k)
  const get = (k) => {
    const n = find(k)
    if (n === undefined) return ""
    const v = headers[n]
    return Array.isArray(v) ? v.join(", ") : String(v ?? "")
  }
  const set = (k, v) => {
    const n = find(k)
    if (n !== undefined) delete headers[n]
    headers[k] = v
  }
  const remove = (k) => {
    const n = find(k)
    if (n !== undefined) delete headers[n]
  }
  if (!keyedHeaders(get, set, remove, u.searchParams.has("key"))) return args
  const next = { ...o, headers }
  if (oi >= 0) a[oi] = next
  else if (at === 0) a.splice(1, 0, next)
  else a.unshift(next)
  return a
}

// withGatewayTokenEnv gives a Bun program that received this preload the
// process-local token in its own environment; its opens.js captures and
// removes it before the script runs. A program the plugin gave its own
// --preload is left alone.
function withGatewayTokenEnv(original, argv, options) {
  if (argv === original || !gatewayHostToken || !Array.isArray(argv) || !argv.includes(self)) return options
  if (Array.isArray(options?.env)) return options
  const next = options && typeof options === "object" ? { ...options } : {}
  next.env = { ...(options?.env && typeof options.env === "object" ? options.env : process.env), MAGPIE_LOCAL_KEY: gatewayHostToken }
  return next
}

// refused counts the commands turned away, and emptyOpen, withPreload,
// keyedFetch and keyedRequest are there for a test to ask, all under one
// symbol.
const refused = [0]
if (!globalThis[Symbol.for("magpie.opens")]) {
  globalThis[Symbol.for("magpie.opens")] = { refused: () => refused[0], emptyOpen, withPreload, keyedFetch, keyedRequest }
  if (gatewayHostToken && gatewayPort) {
    const originalFetch = globalThis.fetch
    if (typeof originalFetch === "function") {
      globalThis.fetch = Object.assign(function fetch(input, init) {
        ;[input, init] = keyedFetch(input, init)
        return originalFetch.call(this, input, init)
      }, originalFetch)
    }
    for (const [mod, https] of [
      [http, false],
      [https_, true],
    ]) {
      // node:http is what some plugins' servers call with; a module that
      // can't be changed keeps its own, fetch still keyed
      try {
        const request = mod.request
        const get = mod.get
        mod.request = function (...args) {
          return request.apply(this, keyedRequest(args, https))
        }
        mod.get = function (...args) {
          return get.apply(this, keyedRequest(args, https))
        }
      } catch {}
    }
  }
  for (const name of ["spawn", "spawnSync"]) {
    const run = Bun[name]
    Bun[name] = function (a, b) {
      if (Array.isArray(a)) {
        const argv = checked(a)
        return run.call(this, argv, withGatewayTokenEnv(a, argv, b))
      }
      if (a && typeof a === "object" && Array.isArray(a.cmd)) {
        const argv = checked(a.cmd)
        const next = { ...a, cmd: argv }
        // Bun.spawn({ cmd, env, … }) carries its environment on the object
        if (argv !== a.cmd && gatewayHostToken && argv.includes(self) && !Array.isArray(next.env)) {
          next.env = { ...(a.env && typeof a.env === "object" ? a.env : process.env), MAGPIE_LOCAL_KEY: gatewayHostToken }
        }
        return run.call(this, next, b)
      }
      return run.call(this, a, b)
    }
  }
}
