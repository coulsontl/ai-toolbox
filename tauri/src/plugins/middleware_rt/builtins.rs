//! Web-platform globals Magpie's middleware runtime provides.
//!
//! Magpie runs middleware in `moejs`, which ships `TextEncoder`,
//! `TextDecoder`, `btoa` / `atob`, `structuredClone` and `queueMicrotask`.
//! Community middleware (for example `magpie-history-freeze` and
//! `magpie-compress-core`) relies on `new TextEncoder().encode(...)`, so the
//! `rquickjs` sandbox mirrors the same set. Network and timer globals
//! (`fetch`, `URL`, `setTimeout`, `Buffer`) stay absent on purpose: the
//! sandbox has no I/O of its own, matching Magpie.

use rquickjs::{ArrayBuffer, Ctx, Function, Object, TypedArray};

const BUILTINS_JS: &str = r#"
(() => {
  const helpers = globalThis.__aiToolboxBuiltins;
  const utf8Encode = helpers.utf8Encode;
  const utf8Decode = helpers.utf8Decode;
  delete globalThis.__aiToolboxBuiltins;

  const toBytes = (input) => {
    if (input === undefined || input === null) return new Uint8Array(0);
    if (input instanceof ArrayBuffer) return new Uint8Array(input);
    if (ArrayBuffer.isView(input)) {
      return new Uint8Array(input.buffer, input.byteOffset, input.byteLength);
    }
    throw new TypeError("The provided value is not of type '(ArrayBuffer or ArrayBufferView)'");
  };

  class TextEncoder {
    get encoding() { return "utf-8"; }
    encode(input = "") {
      return new Uint8Array(utf8Encode(String(input)));
    }
    encodeInto(src, dest) {
      if (!(dest instanceof Uint8Array)) {
        throw new TypeError("TextEncoder.encodeInto requires a Uint8Array destination");
      }
      const text = String(src);
      let read = 0;
      let written = 0;
      while (read < text.length) {
        let cp = text.codePointAt(read);
        let units = 1;
        if (cp > 0xFFFF) {
          units = 2;
        } else if (cp >= 0xD800 && cp <= 0xDFFF) {
          cp = 0xFFFD;
        }
        let length;
        if (cp < 0x80) length = 1;
        else if (cp < 0x800) length = 2;
        else if (cp < 0x10000) length = 3;
        else length = 4;
        if (written + length > dest.length) break;
        if (length === 1) {
          dest[written] = cp;
        } else if (length === 2) {
          dest[written] = 0xC0 | (cp >> 6);
          dest[written + 1] = 0x80 | (cp & 0x3F);
        } else if (length === 3) {
          dest[written] = 0xE0 | (cp >> 12);
          dest[written + 1] = 0x80 | ((cp >> 6) & 0x3F);
          dest[written + 2] = 0x80 | (cp & 0x3F);
        } else {
          dest[written] = 0xF0 | (cp >> 18);
          dest[written + 1] = 0x80 | ((cp >> 12) & 0x3F);
          dest[written + 2] = 0x80 | ((cp >> 6) & 0x3F);
          dest[written + 3] = 0x80 | (cp & 0x3F);
        }
        written += length;
        read += units;
      }
      return { read, written };
    }
  }

  class TextDecoder {
    constructor(label = "utf-8", options = undefined) {
      if (label !== null && typeof label === "object") {
        options = label;
        label = "utf-8";
      }
      const normalized = String(label === undefined ? "utf-8" : label).trim().toLowerCase();
      if (normalized !== "utf-8" && normalized !== "utf8" && normalized !== "unicode-1-1-utf-8") {
        throw new RangeError("The encoding label provided ('" + label + "') is invalid.");
      }
      const opts = options !== null && typeof options === "object" ? options : {};
      this._encoding = "utf-8";
      this._fatal = !!opts.fatal;
      this._ignoreBOM = !!opts.ignoreBOM;
    }
    get encoding() { return this._encoding; }
    get fatal() { return this._fatal; }
    get ignoreBOM() { return this._ignoreBOM; }
    decode(input = undefined, options = undefined) {
      const bytes = toBytes(input);
      const fatal = options !== null && typeof options === "object" && options.fatal !== undefined
        ? !!options.fatal
        : this._fatal;
      const text = utf8Decode(bytes, fatal);
      if (text == null) {
        throw new TypeError("The encoded data was not valid for encoding utf-8");
      }
      let result = text;
      const ignoreBOM = options !== null && typeof options === "object" && options.ignoreBOM !== undefined
        ? !!options.ignoreBOM
        : this._ignoreBOM;
      if (!ignoreBOM && result.charCodeAt(0) === 0xFEFF) {
        result = result.slice(1);
      }
      return result;
    }
  }

  const BASE64 = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

  const invalidCharacterError = (message) => {
    const error = new Error(message);
    error.name = "InvalidCharacterError";
    return error;
  };

  const btoa = (input) => {
    const text = String(input);
    let out = "";
    for (let index = 0; index < text.length; index += 3) {
      const first = text.charCodeAt(index);
      if (first > 0xFF) throw invalidCharacterError("The string to be encoded contains characters outside of the Latin1 range.");
      const hasSecond = index + 1 < text.length;
      const hasThird = index + 2 < text.length;
      const second = hasSecond ? text.charCodeAt(index + 1) : 0;
      if (hasSecond && second > 0xFF) throw invalidCharacterError("The string to be encoded contains characters outside of the Latin1 range.");
      const third = hasThird ? text.charCodeAt(index + 2) : 0;
      if (hasThird && third > 0xFF) throw invalidCharacterError("The string to be encoded contains characters outside of the Latin1 range.");
      out += BASE64[first >> 2];
      out += BASE64[((first & 3) << 4) | (second >> 4)];
      out += hasSecond ? BASE64[((second & 15) << 2) | (third >> 6)] : "=";
      out += hasThird ? BASE64[third & 63] : "=";
    }
    return out;
  };

  const atob = (input) => {
    let data = String(input).replace(/[\t\n\f\r ]+/g, "");
    if (data.length % 4 === 0) {
      if (data.endsWith("==")) data = data.slice(0, -2);
      else if (data.endsWith("=")) data = data.slice(0, -1);
    }
    if (data.length % 4 === 1) {
      throw invalidCharacterError("The string to be decoded is not correctly encoded.");
    }
    let out = "";
    let buffer = 0;
    let bits = 0;
    for (let index = 0; index < data.length; index += 1) {
      const value = BASE64.indexOf(data[index]);
      if (value < 0) {
        throw invalidCharacterError("The string to be decoded is not correctly encoded.");
      }
      buffer = (buffer << 6) | value;
      bits += 6;
      if (bits >= 8) {
        bits -= 8;
        out += String.fromCharCode((buffer >> bits) & 0xFF);
        buffer &= (1 << bits) - 1;
      }
    }
    return out;
  };

  const cloneValue = (value, seen) => {
    if (value === null || (typeof value !== "object" && typeof value !== "function")) {
      if (typeof value === "symbol") {
        const error = new Error("value could not be cloned");
        error.name = "DataCloneError";
        throw error;
      }
      return value;
    }
    if (typeof value === "function") {
      const error = new Error("value could not be cloned");
      error.name = "DataCloneError";
      throw error;
    }
    if (seen.has(value)) return seen.get(value);
    const tag = Object.prototype.toString.call(value);
    if (tag === "[object Date]") {
      const date = new Date(value.getTime());
      seen.set(value, date);
      return date;
    }
    if (tag === "[object RegExp]") {
      const regexp = new RegExp(value.source, value.flags);
      regexp.lastIndex = value.lastIndex;
      seen.set(value, regexp);
      return regexp;
    }
    if (value instanceof ArrayBuffer) {
      const copy = value.slice(0);
      seen.set(value, copy);
      return copy;
    }
    if (ArrayBuffer.isView(value)) {
      if (value instanceof DataView) {
        const bufferCopy = value.buffer.slice(0);
        const viewCopy = new DataView(bufferCopy, value.byteOffset, value.byteLength);
        seen.set(value, viewCopy);
        return viewCopy;
      }
      const typedCopy = new value.constructor(value);
      seen.set(value, typedCopy);
      return typedCopy;
    }
    if (value instanceof Map) {
      const copy = new Map();
      seen.set(value, copy);
      for (const [key, entry] of value) {
        copy.set(cloneValue(key, seen), cloneValue(entry, seen));
      }
      return copy;
    }
    if (value instanceof Set) {
      const copy = new Set();
      seen.set(value, copy);
      for (const entry of value) copy.add(cloneValue(entry, seen));
      return copy;
    }
    if (Array.isArray(value)) {
      const copy = new Array(value.length);
      seen.set(value, copy);
      for (let index = 0; index < value.length; index += 1) {
        if (index in value) copy[index] = cloneValue(value[index], seen);
      }
      return copy;
    }
    if (tag === "[object Error]" && typeof value.constructor === "function") {
      try {
        const copy = new value.constructor(value.message);
        copy.name = value.name;
        if (typeof value.stack === "string") copy.stack = value.stack;
        seen.set(value, copy);
        return copy;
      } catch (_) {}
    }
    const copy = {};
    seen.set(value, copy);
    for (const key of Object.keys(value)) {
      copy[key] = cloneValue(value[key], seen);
    }
    return copy;
  };

  const structuredClone = (value) => cloneValue(value, new Map());

  const queueMicrotask = (callback) => {
    if (typeof callback !== "function") {
      throw new TypeError("queueMicrotask: callback is not a function");
    }
    Promise.resolve().then(() => callback());
  };

  globalThis.TextEncoder = TextEncoder;
  globalThis.TextDecoder = TextDecoder;
  globalThis.btoa = btoa;
  globalThis.atob = atob;
  globalThis.structuredClone = structuredClone;
  globalThis.queueMicrotask = queueMicrotask;
})();
"#;

/// Install `TextEncoder`, `TextDecoder`, `btoa`, `atob`, `structuredClone` and
/// `queueMicrotask` on a fresh middleware context.
pub(crate) fn install<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<()> {
    let helpers = Object::new(ctx.clone())?;
    helpers.set(
        "utf8Encode",
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>, input: String| -> rquickjs::Result<ArrayBuffer<'js>> {
                ArrayBuffer::from_source(ctx, input.into_bytes())
            },
        )?,
    )?;
    helpers.set(
        "utf8Decode",
        Function::new(
            ctx.clone(),
            |bytes: TypedArray<'js, u8>, fatal: bool| -> rquickjs::Result<Option<String>> {
                // Copy before returning to JS; the borrowed view aliases engine memory.
                let Some(raw) = (unsafe { bytes.as_bytes() }).map(<[u8]>::to_vec) else {
                    return Ok(None);
                };
                if fatal {
                    Ok(std::str::from_utf8(&raw).ok().map(str::to_owned))
                } else {
                    Ok(Some(String::from_utf8_lossy(&raw).into_owned()))
                }
            },
        )?,
    )?;
    let globals = ctx.globals();
    globals.set("__aiToolboxBuiltins", helpers)?;
    ctx.eval::<(), _>(BUILTINS_JS)?;
    Ok(())
}
