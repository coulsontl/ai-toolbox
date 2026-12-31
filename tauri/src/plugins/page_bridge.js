// AI Toolbox's page side of a custom plugin page's messages, compatible with
// Magpie's pagebridge.js. The page server serves this file beside every
// plugin page at `_magpie/bridge.js`; a page loads it with
// <script src="_magpie/bridge.js"></script>.
//
//   await magpie.ready            the host's theme, once it has answered
//   magpie.theme                  { dark, lang, tokens: { bg, fg, … },
//                                 wall }: wall is true while the host draws a
//                                 picture behind its pages, and the page's html
//                                 and body become clear so it shows through
//   magpie.onTheme(fn)            fn(theme) on each change of it
//   await magpie.options.get()    the plugin's own options
//   await magpie.options.set(o)   sets them, and answers with them; 1 MiB of
//                                 JSON at most, refused over it with an error
//                                 whose code is "options_too_large"
//   await magpie.read(name, p)    a read its package.json's
//                                 magpie.permissions declares
//   await magpie.copy(text)       puts text on the clipboard (text.copy) and
//                                 answers { ok: true }
//   magpie.text.copy(text)        the same call on the text helper
//   await magpie.open(url)        opens an external http(s) address in the
//                                 browser (the frame's sandbox has no popups),
//                                 and answers { ok: true }. Only while the page
//                                 is seen, on the reader's click or key in it,
//                                 one at a time; plain clicks on external
//                                 <a target="_blank"> links call it for the page
//   await magpie.image.copy(png)  puts a picture on the clipboard
//   await magpie.image.save(png, name)
//                                 saves it in Downloads and answers { path }
//   magpie.busy(active)           tells the host the page is working, so its
//                                 frame is kept while it is hidden
//   await magpie.storage.get/set/delete/list/clear
//                                 the plugin's private key-value store
//                                 (needs the storage:kv permission)
//   await magpie.files.readText/writeText/readBytes/writeBytes/list/stat/delete
//                                 the plugin's private file tree
//                                 (needs the storage:files permission)
//   await magpie.openPlugin(name) opens the host's plugin sheet for a package
//   magpie.visible                false while the reader is on another page
//   magpie.onVisibility(fn)       fn(visible) as the reader leaves and returns
//   magpie.onAction(fn)           fn({ id, provider | agent: { id, name } })
//   magpie.context                where a panel is ({} for a page)
//   magpie.service                the page's local service, "" when none
//
// Host extensions (`aiToolbox.tabs` pages) also get:
//
//   aiToolbox.fs.listGrants/listDeclaredRoots/requestRoot/revokeGrant
//   aiToolbox.fs.pickDirectory/pickFile      user-approved folders/files
//   aiToolbox.fs.list/stat/readText/readBytes/writeText/writeBytes/mkdir/
//     rename/remove                          operations inside one grant
//   aiToolbox.sqlite.tables/schema/query     read-only SQLite inside a grant
//   aiToolbox.net.fetch(url, opts)           allow-listed outbound HTTP
//   aiToolbox.process.launch/exec/listGrants/revokeGrant
//                                            user-approved local executables
//   aiToolbox.webview.mount(id, target, opts)
//     embeds a native webview and tracks the target element's rectangle
//   aiToolbox.webview.openWindow(id, opts)   standalone plugin window
//   aiToolbox.tray.setItems/clear/getItems    the plugin's tray shortcut menu
//   aiToolbox.tray.onClick(fn)               fn({ seq, pluginId, tabId, itemId, checked })
//   aiToolbox.tasks.list/get/register/update/unregister/runNow/stop/getRuns
//                                            the plugin's dynamic scheduled tasks
//   aiToolbox.tasks.onTrigger(fn)            fn({ runId, taskId, trigger, actionId, params })
//     — the callback's return value becomes the run result; throwing marks it failed
//   aiToolbox.tasks.onStatusChange(fn)       fn({ taskId, status, change, error })
//   aiToolbox.channels.listQuotas()          sanitized account + custom-channel quotas
//                                            (needs channels:quota:read)
//   aiToolbox.channels.reportQuota(channelId, payload)
//                                            stores a plugin-reported snapshot
//                                            (needs channels:quota:write)
//   aiToolbox.gateway.getSummary/getTrends/getProviderStats/getModelStats/
//     getProjectStats/getSummaryByCli/getTools
//                                            read-only gateway statistics
//                                            (needs gateway:stats:read)
//   aiToolbox.gateway.onFilterChange(fn)      fn(filter) on the host's filter changes
//   aiToolbox.gateway.resize(height)          asks the host widget frame to resize
//   aiToolbox.notify.send(title, body, data)  sends a notification through the
//                                            user's configured channels
//                                            (needs tasks:notify)
//
// A page may never reach the network or the host's API itself: the page
// server's policy allows only the page's own files, and everything that needs
// the host goes through the parent frame, which answers only what the
// package declared. `window.aiToolbox` and `window.aiToolboxPlugin` mirror the
// same API for host-specific extensions.
//
// What the page leaves unstyled takes the host's look: the bridge adds a
// stylesheet of no weight (:where()) for the font, colours, headings,
// buttons, fields and tables, and the theme's colours are the page's
// --magpie-<token> variables. A panel is marked with `data-magpie-panel` so
// its root is transparent over the card behind it, and the bridge's own
// buttons, fields and pre use the in-flow --magpie-pane surface.
(() => {
  const connected = window.parent !== window;
  // Extract the per-frame nonce passed via URL fragment so an external page
  // navigated into the sandboxed iframe cannot spoof host bridge calls even
  // before the host's `load` event fires.
  let bridgeNonce = "";
  try {
    const rawHash = String(location.hash || "").replace(/^#/, "");
    if (rawHash) {
      const parts = rawHash.split("&");
      const kept = [];
      for (const part of parts) {
        if (part.startsWith("_magpie_nonce=")) {
          bridgeNonce = decodeURIComponent(part.slice("_magpie_nonce=".length));
        } else if (part) {
          kept.push(part);
        }
      }
      if (bridgeNonce) {
        try {
          const clean = kept.length ? "#" + kept.join("&") : "";
          history.replaceState(null, "", location.pathname + location.search + clean);
        } catch {
          /* sandboxed opaque origin may disallow replaceState */
        }
      }
    }
  } catch {
    /* ignore hash parsing failure */
  }
  const waiting = new Map();
  let next = 0;
  const themed = [];
  const watched = [];
  let acting = null;
  const acted = [];
  let trayActing = null;
  const trayActed = [];
  let taskTriggering = null;
  const taskTriggered = [];
  const taskStatusWatched = [];
  let gatewayFilter = null;
  const gatewayFilterWatched = [];

  function report(error) {
    if (!connected) return;
    parent.postMessage(
      { magpie: 1, nonce: bridgeNonce, method: "error", params: { message: String(error?.message || error) } },
      "*"
    );
  }

  function call(method, params, timeoutMs = 15000) {
    if (!connected) {
      return Promise.reject(new Error(`AI Toolbox page bridge is not connected (${method})`));
    }
    const id = ++next;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        if (waiting.delete(id)) {
          reject(new Error(`The AI Toolbox host did not answer ${method}`));
        }
      }, timeoutMs);
      waiting.set(id, { resolve, reject, timer });
      parent.postMessage({ magpie: 1, nonce: bridgeNonce, id, method, params }, "*");
    });
  }

  function defaultTheme() {
    let dark = false;
    try {
      dark = matchMedia("(prefers-color-scheme: dark)").matches;
    } catch {
      /* no media query support */
    }
    const lang = String(document.documentElement.lang || navigator.language || "en").split("-")[0];
    return { dark, lang, tokens: {}, wall: false };
  }

  function paint(theme) {
    const root = document.documentElement;
    root.dataset.theme = theme.dark ? "dark" : "light";
    // A light frame is light only, so a browser that repaints light pages dark
    // leaves the frame as the host left it.
    root.style.colorScheme = theme.dark ? "dark" : "light only";
    root.lang = theme.lang || "en";
    root.toggleAttribute("data-magpie-wall", !!theme.wall);
    for (const [key, value] of Object.entries(theme.tokens || {})) {
      root.style.setProperty("--magpie-" + key, value);
    }
  }

  addEventListener("message", (event) => {
    if (event.source !== parent) return;
    const message = event.data;
    if (!message || message.magpie !== 1) return;

    if (message.event === "theme") {
      api.theme = message.data;
      paint(message.data);
      for (const fn of themed) {
        try {
          fn(message.data);
        } catch (error) {
          report(error);
        }
      }
      return;
    }
    if (message.event === "visibility") {
      api.visible = !!message.data?.visible;
      for (const fn of watched) {
        try {
          fn(api.visible);
        } catch (error) {
          report(error);
        }
      }
      return;
    }
    if (message.event === "action") {
      if (acting) act(message.data);
      else acted.push(message.data);
      return;
    }
    if (message.event === "trayClick") {
      // Buffered like `onAction`: the tray can be clicked before the page has
      // registered its handler (for example while the handshake is still in
      // flight).
      if (trayActing) actTray(message.data);
      else trayActed.push(message.data);
      return;
    }
    if (message.event === "taskTrigger") {
      // Buffered like `onAction`: a scheduled run can land before the page has
      // registered `onTrigger`.
      if (taskTriggering) actTaskTrigger(message.data);
      else {
        taskTriggered.push(message.data);
        while (taskTriggered.length > 32) taskTriggered.shift();
      }
      return;
    }
    if (message.event === "taskStatusChange") {
      for (const fn of taskStatusWatched) {
        try {
          fn(message.data);
        } catch (error) {
          report(error);
        }
      }
      return;
    }
    if (message.event === "gatewayFilter") {
      gatewayFilter = message.data || {};
      for (const fn of gatewayFilterWatched) {
        try {
          fn(gatewayFilter);
        } catch (error) {
          report(error);
        }
      }
      return;
    }

    const waiter = waiting.get(message.id);
    if (!waiter) return;
    waiting.delete(message.id);
    clearTimeout(waiter.timer);
    if (message.error) {
      waiter.reject(
        Object.assign(
          new Error(message.error),
          typeof message.code === "string" ? { code: message.code } : {}
        )
      );
    } else waiter.resolve(message.result);
  });

  // What the page's own code did wrong is what breaks it. Two things that
  // reach its error handlers are not that: a browser extension's script, and
  // a read of storage or another frame the sandbox shuts out. Ported from
  // Magpie's pagebridge.js so a sandboxed page is not reported as broken.
  function foreign(error, file) {
    const where = String(file || "") + "\n" + String(error?.stack || "");
    if (/(?:chrome|moz|safari-web)-extension:\/\//i.test(where)) return true;
    const why = String(error?.message);
    if (error?.name === "SecurityError") {
      if (/The operation is insecure/.test(why)) return true;
      if (
        /(?:local|session)Storage|\bstorage\b|cookie/i.test(why) &&
        /sandboxed|allow-same-origin/i.test(why)
      ) {
        return true;
      }
      if (/Blocked a frame (?:with origin|at )/.test(why)) return true;
    }
    return false;
  }

  // A script's error reaches a sandboxed page only as "Script error." (its
  // files are another origin's to it); the host then shows its own "This page
  // stopped working" instead.
  addEventListener("error", (event) => {
    if (/ResizeObserver loop/.test(event.message)) {
      event.preventDefault();
      return;
    }
    if (foreign(event.error, event.filename)) {
      event.preventDefault();
      return;
    }
    report(event.error || (event.message === "Script error." ? "" : event.message));
  });
  addEventListener("unhandledrejection", (event) => {
    if (foreign(event.reason)) {
      event.preventDefault();
      return;
    }
    report(event.reason);
  });

  function act(data) {
    try {
      Promise.resolve(acting(data)).catch(report);
    } catch (error) {
      report(error);
    }
  }

  function actTray(data) {
    try {
      Promise.resolve(trayActing(data)).catch(report);
    } catch (error) {
      report(error);
    }
  }

  function completeTaskRun(runId, outcome) {
    if (typeof runId !== "string" || !runId) return;
    call("extension.tasks.completeEvent", { runId, outcome }, 15000).catch(report);
  }

  // A trigger handler may return nothing, a message string or a partial
  // outcome object. Every one of those is a success; only a throw is a failure.
  function taskOutcome(value) {
    if (typeof value === "string") {
      return { success: true, status: "success", message: value };
    }
    if (value && typeof value === "object" && !Array.isArray(value)) {
      const outcome = { ...value };
      outcome.success = true;
      if (typeof outcome.status !== "string" || !outcome.status) {
        outcome.status = "success";
      }
      return outcome;
    }
    return { success: true, status: "success" };
  }

  function actTaskTrigger(data) {
    const runId = data && data.runId;
    if (typeof runId !== "string" || !runId) return;
    let result;
    try {
      result = taskTriggering(data);
    } catch (error) {
      report(error);
      completeTaskRun(runId, {
        success: false,
        status: "failed",
        error: String(error?.message || error),
      });
      return;
    }
    Promise.resolve(result).then(
      (value) => completeTaskRun(runId, taskOutcome(value)),
      (error) => {
        report(error);
        completeTaskRun(runId, {
          success: false,
          status: "failed",
          error: String(error?.message || error),
        });
      }
    );
  }

  // A page hands a picture over as a canvas's toBlob (a Blob), an
  // ArrayBuffer/Uint8Array or an already encoded string. The host takes a
  // data URL or plain base64, so blobs and buffers are read as one.
  function imageData(png) {
    if (typeof png === "string") return Promise.resolve(png);
    let blob = png;
    if (png instanceof ArrayBuffer) blob = new Blob([png]);
    else if (ArrayBuffer.isView(png)) {
      blob = new Blob([png.buffer.slice(png.byteOffset, png.byteOffset + png.byteLength)]);
    }
    if (typeof Blob === "undefined" || !(blob instanceof Blob)) {
      return Promise.reject(
        new TypeError("magpie.image expects a Blob, ArrayBuffer, Uint8Array, base64 or data URL")
      );
    }
    return new Promise((resolve, reject) => {
      const reader = new FileReader();
      reader.onload = () => resolve(String(reader.result || ""));
      reader.onerror = () => reject(reader.error || new Error("The picture could not be read"));
      reader.readAsDataURL(blob);
    });
  }

  // A rectangle may be an element or a plain {x, y, width, height} object.
  function rectOf(target) {
    if (!target) return null;
    if (typeof target.getBoundingClientRect === "function") {
      const rect = target.getBoundingClientRect();
      return {
        x: rect.x,
        y: rect.y,
        width: rect.width,
        height: rect.height,
      };
    }
    return {
      x: Number(target.x || 0),
      y: Number(target.y || 0),
      width: Number(target.width || 0),
      height: Number(target.height || 0),
    };
  }

  // A mounted native webview binds to a DOM element: ResizeObserver plus
  // throttled resize/scroll reports keep it aligned with the page's layout.
  function trackRect(element, slotId, report) {
    let timer = 0;
    let last = "";
    const flush = () => {
      timer = 0;
      const rect = rectOf(element);
      if (!rect) return;
      const stamp = `${rect.x}:${rect.y}:${rect.width}:${rect.height}`;
      if (stamp === last) return;
      last = stamp;
      call("extension.webview.setBounds", { slotId, bounds: rect }, 15000).catch(report);
    };
    const schedule = () => {
      if (!timer) timer = setTimeout(flush, 100);
    };
    let observer = null;
    try {
      observer = new ResizeObserver(schedule);
      observer.observe(element);
    } catch {
      /* no ResizeObserver: resize events still keep the shape roughly in step */
    }
    addEventListener("resize", schedule, { passive: true });
    addEventListener("scroll", schedule, { passive: true, capture: true });
    schedule();
    return () => {
      if (timer) clearTimeout(timer);
      timer = 0;
      if (observer) observer.disconnect();
      removeEventListener("resize", schedule);
      removeEventListener("scroll", schedule, { capture: true });
    };
  }

  const api = {
    theme: null,
    ready: null,
    context: {},
    service: "",
    visible: true,
    onTheme(fn) {
      themed.push(fn);
    },
    onVisibility(fn) {
      watched.push(fn);
    },
    onAction(fn) {
      acting = fn;
      for (const data of acted.splice(0)) act(data);
    },
    options: {
      get: () => call("options.get", {}).catch(() => ({})),
      set: (options) => call("options.set", { options }),
    },
    read: (name, params) => call("read", { name, params }),
    openPlugin: (name) => call("plugin.open", { name }),
    open: (url) => call("url.open", { url }),
    copy: (text) => call("text.copy", { text }),
    text: {
      copy: (text) => call("text.copy", { text }),
    },
    busy: (active) => {
      if (!connected) return;
      parent.postMessage(
        { magpie: 1, nonce: bridgeNonce, event: "busy", data: { busy: Boolean(active) } },
        "*"
      );
    },
    image: {
      copy: (png) => imageData(png).then((data) => call("image.copy", { png: data })),
      save: (png, name) =>
        imageData(png).then((data) => call("image.save", { png: data, name })),
    },
    storage: {
      get: (key) => call("storage.get", { key }),
      set: (key, value) => call("storage.set", { key, value }),
      delete: (key) =>
        call("storage.delete", { key }).then((result) => !!result?.deleted),
      list: (prefix) => call("storage.list", { prefix }),
      clear: () => call("storage.clear", {}),
    },
    files: {
      readText: (path) =>
        call("files.readText", { path }).then((result) => result?.content ?? ""),
      writeText: (path, content) => call("files.writeText", { path, content }),
      readBytes: (path) =>
        call("files.readBytes", { path }).then((result) => result?.base64 ?? ""),
      writeBytes: (path, base64) => call("files.writeBytes", { path, content: base64 }),
      list: (path) => call("files.list", { path }),
      stat: (path) => call("files.stat", { path }),
      delete: (path) =>
        call("files.delete", { path }).then((result) => !!result?.deleted),
    },
    // Host extension: user-approved directories/files (`aiToolbox.fsRoots`).
    fs: {
      listGrants: () => call("extension.fs.listGrants", {}, 15000),
      listDeclaredRoots: () => call("extension.fs.listDeclaredRoots", {}, 15000),
      requestRoot: (declaredId) =>
        call("extension.fs.approveDeclaredRoot", { declaredId }, 30000),
      pickDirectory: (opts = {}) =>
        call(
          "extension.fs.pickDirectory",
          { mode: opts.mode || "read", label: opts.label || "", title: opts.title || "" },
          120000
        ),
      pickFile: (opts = {}) =>
        call(
          "extension.fs.pickFile",
          { mode: opts.mode || "read", label: opts.label || "", title: opts.title || "" },
          120000
        ),
      revokeGrant: (grantId) =>
        call("extension.fs.revokeGrant", { grantId }, 15000).then(
          (result) => !!result?.revoked
        ),
      list: (grantId, relPath, opts = {}) =>
        call(
          "extension.fs.op",
          {
            op: "list",
            grantId,
            relPath: relPath || "",
            recursive: !!opts.recursive,
            limit: opts.limit,
            cursor: opts.cursor,
          },
          60000
        ),
      stat: (grantId, relPath) =>
        call("extension.fs.op", { op: "stat", grantId, relPath: relPath || "" }, 30000),
      readText: (grantId, relPath, opts = {}) =>
        call(
          "extension.fs.op",
          {
            op: "readText",
            grantId,
            relPath: relPath || "",
            offset: opts.offset,
            maxBytes: opts.maxBytes,
          },
          60000
        ),
      readBytes: (grantId, relPath, opts = {}) =>
        call(
          "extension.fs.op",
          {
            op: "readBytes",
            grantId,
            relPath: relPath || "",
            offset: opts.offset,
            maxBytes: opts.maxBytes,
          },
          60000
        ),
      writeText: (grantId, relPath, content) =>
        call(
          "extension.fs.op",
          { op: "writeText", grantId, relPath: relPath || "", content: String(content) },
          60000
        ),
      writeBytes: (grantId, relPath, base64) =>
        call(
          "extension.fs.op",
          { op: "writeBytes", grantId, relPath: relPath || "", base64: String(base64) },
          60000
        ),
      mkdir: (grantId, relPath) =>
        call("extension.fs.op", { op: "mkdir", grantId, relPath: relPath || "" }, 30000),
      rename: (grantId, from, to) =>
        call("extension.fs.op", { op: "rename", grantId, from, to }, 30000),
      remove: (grantId, relPath, opts = {}) =>
        call(
          "extension.fs.op",
          {
            op: "remove",
            grantId,
            relPath: relPath || "",
            recursive: !!opts.recursive,
          },
          60000
        ),
    },
    // Host extension: read-only SQLite inside an approved grant.
    sqlite: {
      tables: (grantId, relPath) =>
        call(
          "extension.sqlite.op",
          { op: "tables", grantId, relPath: relPath || "" },
          30000
        ),
      schema: (grantId, relPath, table) =>
        call(
          "extension.sqlite.op",
          { op: "schema", grantId, relPath: relPath || "", table },
          30000
        ),
      query: (grantId, relPath, sql, params, opts = {}) =>
        call(
          "extension.sqlite.op",
          {
            op: "query",
            grantId,
            relPath: relPath || "",
            sql,
            params: params || [],
            limit: opts.limit,
            timeoutMs: opts.timeoutMs,
          },
          60000
        ),
    },
    // Host extension: allow-listed outbound HTTP (`aiToolbox.net.allowHosts`).
    net: {
      fetch: (url, opts = {}) => {
        const timeoutMs = Math.min(
          120000,
          Math.max(1000, Number(opts.timeoutMs) || 30000)
        );
        const body =
          opts.body == null
            ? undefined
            : typeof opts.body === "string"
              ? opts.body
              : JSON.stringify(opts.body);
        return call(
          "extension.net.fetch",
          {
            url,
            method: opts.method,
            headers: opts.headers || {},
            bodyText: body,
            bodyBase64: opts.bodyBase64,
            timeoutMs,
            responseType: opts.responseType,
          },
          timeoutMs + 5000
        );
      },
    },
    // Host extension: run a local executable (`process:spawn`). Every call
    // asks the host to show its approval prompt first; `listGrants` and
    // `revokeGrant` manage the remembered approvals.
    process: {
      launch: (opts = {}) => call("extension.process.launch", opts || {}, 120000),
      exec: (opts = {}) => call("extension.process.exec", opts || {}, 120000),
      listGrants: () => call("extension.process.listGrants", {}, 15000),
      revokeGrant: (grantId) => call("extension.process.revokeGrant", { grantId }, 15000),
    },
    // Host extension: the plugin's system-tray shortcut menu. Runtime updates
    // need the `tray:menu` permission; a static `aiToolbox.tray` manifest does
    // not go through this API.
    tray: {
      setItems: (items) => call("extension.tray.setItems", { items }, 15000),
      clear: () => call("extension.tray.clear", {}, 15000),
      getItems: () => call("extension.tray.getItems", {}, 15000),
      onClick(fn) {
        trayActing = fn;
        for (const data of trayActed.splice(0)) actTray(data);
      },
    },
    // Host extension: isolated native webviews owned by the host.
    webview: {
      mount(id, targetOrRect, opts = {}) {
        const slotId = String(id);
        const element =
          targetOrRect && typeof targetOrRect.getBoundingClientRect === "function"
            ? targetOrRect
            : null;
        const bounds =
          (element ? rectOf(element) : rectOf(targetOrRect || opts.bounds)) || {
            x: 0,
            y: 0,
            width: 0,
            height: 0,
          };
        return call(
          "extension.webview.mount",
          {
            slotId,
            url: String(opts.url || ""),
            profile: opts.profile,
            bounds,
            visible: opts.visible !== false,
          },
          20000
        ).then(() => {
          const stop = element ? trackRect(element, slotId, report) : () => {};
          return {
            navigate: (url) =>
              call("extension.webview.navigate", { slotId, url }, 20000),
            reload: () => call("extension.webview.reload", { slotId }, 20000),
            setVisible: (value) =>
              call("extension.webview.setVisible", { slotId, visible: !!value }, 15000),
            setBounds: (rect) =>
              call(
                "extension.webview.setBounds",
                { slotId, bounds: rectOf(rect) },
                15000
              ),
            unmount: () => {
              stop();
              return call("extension.webview.unmount", { slotId }, 15000);
            },
          };
        });
      },
      setBounds: (id, rect) =>
        call(
          "extension.webview.setBounds",
          { slotId: String(id), bounds: rectOf(rect) },
          15000
        ),
      setVisible: (id, visible) =>
        call(
          "extension.webview.setVisible",
          { slotId: String(id), visible: !!visible },
          15000
        ),
      navigate: (id, url) =>
        call("extension.webview.navigate", { slotId: String(id), url }, 20000),
      reload: (id) =>
        call("extension.webview.reload", { slotId: String(id) }, 20000),
      unmount: (id) =>
        call("extension.webview.unmount", { slotId: String(id) }, 15000),
      openWindow: (id, opts = {}) =>
        call(
          "extension.webview.openWindow",
          {
            slotId: String(id),
            url: String(opts.url || ""),
            title: opts.title,
            profile: opts.profile,
            width: opts.width,
            height: opts.height,
          },
          20000
        ),
    },
    // Host extension: this plugin's dynamic scheduled tasks. Every call is
    // re-authorized in Rust against the plugin's manifest permissions.
    tasks: {
      list: () => call("extension.tasks.list", {}, 15000),
      get: (taskId) =>
        call("extension.tasks.get", { taskId: String(taskId) }, 15000),
      register: (spec) =>
        call("extension.tasks.register", { spec: spec || {} }, 20000),
      update: (taskId, patch) =>
        call(
          "extension.tasks.update",
          { taskId: String(taskId), patch: patch || {} },
          15000
        ),
      unregister: (taskId) =>
        call("extension.tasks.unregister", { taskId: String(taskId) }, 15000),
      runNow: (taskId) =>
        call("extension.tasks.run", { taskId: String(taskId) }, 330000),
      stop: (taskId) =>
        call("extension.tasks.stop", { taskId: String(taskId) }, 15000),
      getRuns: (taskId, opts = {}) =>
        call(
          "extension.tasks.runs",
          { taskId: String(taskId), limit: opts.limit },
          30000
        ),
      onTrigger(fn) {
        taskTriggering = fn;
        for (const data of taskTriggered.splice(0)) actTaskTrigger(data);
      },
      onStatusChange(fn) {
        taskStatusWatched.push(fn);
      },
    },
    // Host extension: sanitized channel quota snapshots. Every call is
    // re-authorized in Rust against channels:quota:read / channels:quota:write.
    channels: {
      listQuotas: () => call("channels.listQuotas", {}, 15000),
      reportQuota: (channelId, payload) =>
        call(
          "channels.reportQuota",
          { channelId: String(channelId), payload: payload || {} },
          15000
        ),
    },
    // Host extension: read-only gateway statistics for gateway dashboard
    // widgets. Every call is re-authorized in Rust against gateway:stats:read.
    gateway: {
      getSummary: (params) => call("extension.gateway.summary", params),
      getTrends: (params) => call("extension.gateway.trends", params),
      getProviderStats: (params) => call("extension.gateway.providerStats", params),
      getModelStats: (params) => call("extension.gateway.modelStats", params),
      getProjectStats: (params) => call("extension.gateway.projectStats", params),
      getSummaryByCli: (params) => call("extension.gateway.summaryByCli", params),
      getTools: () => call("extension.gateway.tools"),
      onFilterChange(fn) {
        gatewayFilterWatched.push(fn);
        if (gatewayFilter) {
          try {
            fn(gatewayFilter);
          } catch (error) {
            report(error);
          }
        }
      },
      resize(height) {
        const value = Math.ceil(Number(height));
        if (!Number.isFinite(value) || value <= 0) return;
        if (connected) {
          parent.postMessage(
            { magpie: 1, event: "size", data: { height: Math.min(value, 10000) } },
            "*"
          );
        }
      },
    },
    // Host extension: deliver a notification through the user's configured
    // channels. Re-authorized in Rust against the tasks:notify permission.
    notify: {
      send: (title, body, data) =>
        call(
          "extension.notify.send",
          {
            title: title == null ? "" : String(title),
            body: body == null ? "" : String(body),
            data:
              data && typeof data === "object" && !Array.isArray(data)
                ? data
                : undefined,
          },
          20000
        ),
    },
    error: (error) => report(error),
  };

  api.theme = defaultTheme();
  paint(api.theme);

  // Opened as a standalone document there is no host to greet; fall back to
  // the default theme at once instead of waiting out the timeout.
  api.ready = !connected
    ? Promise.resolve(api.theme)
    : call("hello", undefined, 10000)
        .then(({ context, service, visible, panel, ...theme }) => {
          api.theme = theme;
          document.documentElement.toggleAttribute("data-magpie-panel", !!panel);
          if (visible === false) api.visible = false;
          api.context = context || {};
          api.service = "";
          try {
            if (service) api.service = new URL(service, location.href).href;
          } catch {
            /* no service */
          }
          paint(theme);
          return theme;
        })
        .catch(() => api.theme);

  // How tall the page draws, for a panel's frame; a page's frame fills its
  // view, and the host doesn't heed it there.
  let told = -1;
  const size = () => {
    const height = Math.ceil(document.documentElement.getBoundingClientRect().height);
    if (height === told) return;
    told = height;
    if (connected) parent.postMessage({ magpie: 1, method: "size", params: { height } }, "*");
  };
  const watch = () => {
    try {
      new ResizeObserver(() => size()).observe(document.documentElement);
    } catch {
      /* no ResizeObserver: the host simply doesn't learn the height */
    }
    size();
  };
  if (document.readyState === "loading") addEventListener("DOMContentLoaded", watch);
  else watch();

  // An external <a target="_blank"> in a sandboxed frame is dropped by the
  // browser (sandbox="allow-scripts" has no allow-popups); hand plain
  // left-clicks on http(s) links to the host's url.open bridge.
  document.addEventListener("click", (event) => {
    if (
      event.defaultPrevented ||
      event.button !== 0 ||
      event.metaKey ||
      event.ctrlKey ||
      event.shiftKey ||
      event.altKey
    ) {
      return;
    }
    const anchor = event.target?.closest?.("a[href]");
    if (!anchor || String(anchor.target || "").toLowerCase() !== "_blank") return;
    const raw = (anchor.getAttribute("href") || "").trim();
    if (!/^https?:\/\//i.test(raw)) return;
    event.preventDefault();
    api.open(anchor.href).catch(() => {});
  });

  // The host's look for what the page leaves unstyled: its font, colours,
  // headings, buttons, fields and tables. Every rule is :where(), of no
  // weight, so any rule of the page's wins.
  const base = document.createElement("style");
  base.dataset.magpie = "base";
  base.textContent = `
:where(html) { background: var(--magpie-bg, Canvas); color: var(--magpie-fg, CanvasText); font: 13px/1.45 var(--magpie-font, -apple-system, BlinkMacSystemFont, "Segoe UI", system-ui, sans-serif); -webkit-font-smoothing: antialiased; }
:where(html[data-magpie-panel]) { background: transparent; }
:where(body) { margin: 0; padding: 20px 24px; }
:where(h1, h2, h3, h4) { font-weight: 600; margin: 0 0 8px; letter-spacing: -.01em; }
:where(h1) { font-size: 20px; } :where(h2) { font-size: 15px; } :where(h3, h4) { font-size: 13px; }
:where(p) { margin: 0 0 8px; }
:where(small, .muted) { color: var(--magpie-muted, GrayText); }
:where(a) { color: var(--magpie-accent, LinkText); text-decoration: none; }
:where(a:hover) { text-decoration: underline; }
:where(button, input, textarea, select) { font: inherit; color: inherit; }
:where(button) { background: var(--magpie-pane, var(--magpie-card, ButtonFace)); border: 1px solid var(--magpie-line, ButtonBorder); border-radius: 6px; padding: 3px 10px; }
:where(button:hover:not(:disabled)) { border-color: var(--magpie-muted, ButtonBorder); }
:where(button[aria-pressed="true"], button[aria-selected="true"]) { background: var(--magpie-accent-soft, Highlight); border-color: transparent; color: var(--magpie-accent, HighlightText); }
:where(button:disabled) { opacity: .5; }
:where(input, textarea, select) { background: var(--magpie-pane, var(--magpie-card, Field)); border: 1px solid var(--magpie-line, ButtonBorder); border-radius: 6px; padding: 4px 8px; }
:where(:focus-visible) { outline: 2px solid var(--magpie-accent, Highlight); outline-offset: 1px; }
:where(table) { border-collapse: collapse; width: 100%; }
:where(th) { text-align: left; font-weight: 500; font-size: 12px; color: var(--magpie-muted, GrayText); }
:where(th, td) { padding: 6px 8px; border-bottom: 1px solid var(--magpie-line, ButtonBorder); }
:where(code, kbd, pre) { font-family: var(--magpie-code, ui-monospace, Menlo, monospace); font-size: 12px; }
:where(pre) { background: var(--magpie-pane, var(--magpie-card, Canvas)); border: 1px solid var(--magpie-line, ButtonBorder); border-radius: 8px; padding: 8px 10px; overflow: auto; }
:where(hr) { border: 0; border-top: 1px solid var(--magpie-line, ButtonBorder); margin: 12px 0; }
:where(::selection) { background: var(--magpie-accent-soft, Highlight); }
html[data-magpie-wall], html[data-magpie-wall] > body { background: transparent; }
`;
  (document.head || document.documentElement).prepend(base);

  window.magpie = api;
  window.aiToolboxPlugin = api;
  window.aiToolbox = api;
})();
