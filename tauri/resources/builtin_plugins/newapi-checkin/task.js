/* New API 登录保活与签到 — AI Toolbox sandbox task script.
 *
 * Runs inside the QuickJS-NG sandbox (`tasks/sandbox.rs`): no Node/Web APIs,
 * only standard ES + BigInt + `ctx.{http,storage,notify,crypto,sleep,log,form,task}`.
 *
 * Capabilities (merged from agent2api + all-api-hub):
 *  - `/api/status` probing (quota_per_unit, check-in switches, password login flags)
 *  - multi-fork user-id header fan-out with numeric-only `Rix-Api-User`
 *  - RSA-OAEP-SHA256 password encryption (pure JS BigInt + SHA-256, never downgrades)
 *  - RFC 6238 TOTP + unified `/api/user/login/verify` and legacy `/api/user/login/2fa`
 *  - stateless Dashboard AuthBundle (Bearer + refresh/logout via X-Auth-Session)
 *  - legacy cookie sessions with Set-Cookie merging and token sessions
 *  - New API / Veloera / WONG / AnyRouter / custom check-in protocols with
 *    pre-read, readback confirmation and logout+relogin fallback
 *  - balance delta verification and notify policies
 */

const SESSION_KEY = 'newapi_session_v1';
const DEFAULT_LOGIN_PATH = '/api/user/login?turnstile=';
const DEFAULT_LOGOUT_PATH = '/api/user/logout';
const DEFAULT_SELF_PATH = '/api/user/self';
const DEFAULT_CHECKIN_PATH = '/api/user/checkin';
const POW_CHALLENGE_PATH = '/api/user/pow/challenge';
const VELOERA_CHECKIN_PATH = '/api/user/check_in';
const VELOERA_STATUS_PATH = '/api/user/check_in_status';
const ANYROUTER_SIGN_IN_PATH = '/api/user/sign_in';
const DASHBOARD_REFRESH_PATH = '/api/user/auth/refresh';
const DASHBOARD_LOGOUT_PATH = '/api/user/auth/logout';
const LOGIN_ENCRYPTION_KEY_PATH = '/api/user/login/encryption-key';
const DEFAULT_QUOTA_PER_UNIT = 500000;
const BALANCE_RECHECK_DELAY_MS = 1500;
const DASHBOARD_REFRESH_SKEW_SECS = 60;
const COMPAT_USER_ID_HEADERS = ['New-Api-User', 'Veloera-User', 'X-Api-User', 'voapi-user', 'User-id', 'neo-api-user'];
const NUMERIC_USER_ID_PATTERN = /^\d+$/;
const SUPPORTED_PROTOCOLS = ['auto', 'new_api', 'veloera', 'wong', 'anyrouter', 'custom'];
const DEFAULT_USER_AGENT = 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/136.0.0.0 Safari/537.36';

// ---------------------------------------------------------------------------
// Small generic helpers
// ---------------------------------------------------------------------------

function isRecord(value) { return value !== null && typeof value === 'object' && !Array.isArray(value); }
function hasOwn(object, key) { return Object.prototype.hasOwnProperty.call(object, key); }
function errorMessage(error) { return error && error.message ? String(error.message) : String(error); }
function parseJsonSafe(text) { try { return JSON.parse(text); } catch (error) { return null; } }
function looksLikeHtml(text) { return String(text || '').trimStart().startsWith('<'); }
function pad2(value) { return String(value).padStart(2, '0'); }
function localDayKey(now = new Date()) { return `${now.getFullYear()}-${pad2(now.getMonth() + 1)}-${pad2(now.getDate())}`; }
function localMonthKey(now = new Date()) { return `${now.getFullYear()}-${pad2(now.getMonth() + 1)}`; }

function normalizeBaseUrl(raw) {
  const trimmed = String(raw || '').trim().replace(/\/+$/, '');
  if (!trimmed) throw new Error('请先填写站点网址');
  if (!/^https?:\/\/[^/\s]+/i.test(trimmed)) throw new Error('站点网址格式不正确，请以 https:// 或 http:// 开头');
  return trimmed;
}

function joinUrl(baseUrl, pathPart) {
  const path = String(pathPart || '').trim();
  if (!path) return baseUrl;
  if (/^https?:\/\//i.test(path)) return path;
  return path.startsWith('/') ? `${baseUrl}${path}` : `${baseUrl}/${path}`;
}

function normalizeRawCookie(raw) {
  const text = String(raw || '').trim().replace(/^cookie\s*:\s*/i, '').replace(/[\r\n]+/g, ';');
  return serializeCookieMap(parseCookieHeader(text));
}

function validUserAgent(value) {
  const text = typeof value === 'string' ? value.trim() : '';
  if (!text || /[\u0000-\u001f\u007f]/.test(text)) return '';
  return text.slice(0, 512);
}

function readBrowserSession(ctx) {
  const raw = ctx && ctx.browserSession;
  if (!isRecord(raw)) return null;
  const cookie = normalizeRawCookie(raw.cookie);
  if (!cookie || !cookie.includes('=')) return null;
  const cfClearanceRaw = typeof raw.cfClearance === 'string' ? raw.cfClearance.trim() : '';
  const cfClearance = cfClearanceRaw && !/[\u0000-\u001f\u007f]/.test(cfClearanceRaw) ? cfClearanceRaw : '';
  const userAgent = validUserAgent(raw.userAgent);
  const localStorage = isRecord(raw.localStorage) ? raw.localStorage : {};
  const captureModeRaw = String(raw.captureMode || 'status').trim().toLowerCase();
  const captureMode = ['status', 'checkin', 'cookie_only'].includes(captureModeRaw) ? captureModeRaw : 'status';
  return { cookie, cfClearance, userAgent, localStorage, captureMode };
}

function parseBrowserUserHint(localStorage) {
  const raw = localStorage && localStorage.user;
  if (typeof raw !== 'string' || !raw.trim()) return { userId: '', username: '' };
  const parsed = parseJsonSafe(raw);
  if (!isRecord(parsed)) return { userId: '', username: '' };
  const id = parsed.id !== undefined && parsed.id !== null ? String(parsed.id).trim() : '';
  const username = String(parsed.username || parsed.display_name || parsed.displayName || '').trim();
  return { userId: id, username };
}

function getAuthType(ctx) {
  const raw = String((ctx && ctx.form && ctx.form.authType) || 'password').trim().toLowerCase();
  return raw === 'token' || raw === 'cookie' ? raw : 'password';
}

function isSwitchOn(value) {
  if (typeof value === 'boolean') return value;
  if (typeof value === 'string') return value.trim().toLowerCase() === 'true' || value.trim() === '1';
  return Boolean(value);
}

function resolveConfiguredCheckinPath(ctx) {
  return String((ctx.form && ctx.form.checkinPath) || '').trim() || DEFAULT_CHECKIN_PATH;
}

function isPreviewTrigger(ctx) { return Boolean(ctx && ctx.task && ctx.task.trigger === 'preview'); }
function hasBaseUrl(ctx) { return Boolean(String((ctx.form && ctx.form.baseUrl) || '').trim()); }

function getChallengeMode(ctx) {
  const raw = String((ctx && ctx.form && ctx.form.challengeMode) || 'auto').trim().toLowerCase();
  return ['auto', 'pow', 'turnstile', 'both', 'off'].includes(raw) ? raw : 'auto';
}

function getCfClearanceMode(ctx) {
  const raw = String((ctx && ctx.form && ctx.form.cfClearanceMode) || 'auto').trim().toLowerCase();
  return ['auto', 'always', 'off'].includes(raw) ? raw : 'auto';
}

// ---------------------------------------------------------------------------
// Pure JS bytes / base64 / SHA-256 / SHA-1 / HMAC / Base32 / TOTP / RSA-OAEP
// ---------------------------------------------------------------------------

const BASE64_ALPHABET = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
const BASE32_ALPHABET = 'ABCDEFGHIJKLMNOPQRSTUVWXYZ234567';
const SHA256_K = new Uint32Array([
  0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
  0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
  0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
  0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
  0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
  0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
  0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
  0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
]);

function rotr(value, bits) { return ((value >>> bits) | (value << (32 - bits))) >>> 0; }
function rotl(value, bits) { return ((value << bits) | (value >>> (32 - bits))) >>> 0; }

function utf8Bytes(text) {
  const str = String(text);
  const bytes = [];
  for (let i = 0; i < str.length; i += 1) {
    let code = str.charCodeAt(i);
    if (code >= 0xd800 && code <= 0xdbff && i + 1 < str.length) {
      const next = str.charCodeAt(i + 1);
      if (next >= 0xdc00 && next <= 0xdfff) {
        code = 0x10000 + ((code - 0xd800) << 10) + (next - 0xdc00);
        i += 1;
      }
    }
    if (code < 0x80) bytes.push(code);
    else if (code < 0x800) bytes.push(0xc0 | (code >> 6), 0x80 | (code & 0x3f));
    else if (code < 0x10000) bytes.push(0xe0 | (code >> 12), 0x80 | ((code >> 6) & 0x3f), 0x80 | (code & 0x3f));
    else bytes.push(0xf0 | (code >> 18), 0x80 | ((code >> 12) & 0x3f), 0x80 | ((code >> 6) & 0x3f), 0x80 | (code & 0x3f));
  }
  return Uint8Array.from(bytes);
}

function bytesToBase64(bytes) {
  let output = '';
  for (let i = 0; i < bytes.length; i += 3) {
    const b0 = bytes[i];
    const b1 = i + 1 < bytes.length ? bytes[i + 1] : 0;
    const b2 = i + 2 < bytes.length ? bytes[i + 2] : 0;
    const triple = (b0 << 16) | (b1 << 8) | b2;
    output += BASE64_ALPHABET[(triple >>> 18) & 63] + BASE64_ALPHABET[(triple >>> 12) & 63];
    output += i + 1 < bytes.length ? BASE64_ALPHABET[(triple >>> 6) & 63] : '=';
    output += i + 2 < bytes.length ? BASE64_ALPHABET[triple & 63] : '=';
  }
  return output;
}

function base64ToBytes(text) {
  const clean = String(text || '').replace(/\s+/g, '');
  const lookup = {};
  for (let i = 0; i < BASE64_ALPHABET.length; i += 1) lookup[BASE64_ALPHABET[i]] = i;
  const bytes = [];
  let buffer = 0;
  let bits = 0;
  for (let i = 0; i < clean.length; i += 1) {
    const ch = clean[i];
    if (ch === '=') break;
    const value = lookup[ch];
    if (value === undefined) throw new Error('Base64 内容无效');
    buffer = (buffer << 6) | value;
    bits += 6;
    if (bits >= 8) { bits -= 8; bytes.push((buffer >>> bits) & 0xff); }
  }
  return Uint8Array.from(bytes);
}

function writeBigEndian64(target, offset, value) {
  let remaining = value;
  for (let i = 7; i >= 0; i -= 1) {
    target[offset + i] = remaining % 256;
    remaining = Math.floor(remaining / 256);
  }
}

function sha256Bytes(input) {
  const bytes = input instanceof Uint8Array ? input : Uint8Array.from(input);
  const paddedLength = ((bytes.length + 9 + 63) >> 6) << 6;
  const padded = new Uint8Array(paddedLength);
  padded.set(bytes);
  padded[bytes.length] = 0x80;
  writeBigEndian64(padded, paddedLength - 8, bytes.length * 8);
  let h0 = 0x6a09e667, h1 = 0xbb67ae85, h2 = 0x3c6ef372, h3 = 0xa54ff53a;
  let h4 = 0x510e527f, h5 = 0x9b05688c, h6 = 0x1f83d9ab, h7 = 0x5be0cd19;
  const w = new Uint32Array(64);
  for (let offset = 0; offset < paddedLength; offset += 64) {
    for (let i = 0; i < 16; i += 1) {
      const j = offset + i * 4;
      w[i] = ((padded[j] << 24) | (padded[j + 1] << 16) | (padded[j + 2] << 8) | padded[j + 3]) >>> 0;
    }
    for (let i = 16; i < 64; i += 1) {
      const s0 = rotr(w[i - 15], 7) ^ rotr(w[i - 15], 18) ^ (w[i - 15] >>> 3);
      const s1 = rotr(w[i - 2], 17) ^ rotr(w[i - 2], 19) ^ (w[i - 2] >>> 10);
      w[i] = (w[i - 16] + s0 + w[i - 7] + s1) >>> 0;
    }
    let a = h0, b = h1, c = h2, d = h3, e = h4, f = h5, g = h6, h = h7;
    for (let i = 0; i < 64; i += 1) {
      const s1 = rotr(e, 6) ^ rotr(e, 11) ^ rotr(e, 25);
      const ch = (e & f) ^ (~e & g);
      const temp1 = (h + s1 + ch + SHA256_K[i] + w[i]) >>> 0;
      const s0 = rotr(a, 2) ^ rotr(a, 13) ^ rotr(a, 22);
      const temp2 = (s0 + ((a & b) ^ (a & c) ^ (b & c))) >>> 0;
      h = g; g = f; f = e; e = (d + temp1) >>> 0;
      d = c; c = b; b = a; a = (temp1 + temp2) >>> 0;
    }
    h0 = (h0 + a) >>> 0; h1 = (h1 + b) >>> 0; h2 = (h2 + c) >>> 0; h3 = (h3 + d) >>> 0;
    h4 = (h4 + e) >>> 0; h5 = (h5 + f) >>> 0; h6 = (h6 + g) >>> 0; h7 = (h7 + h) >>> 0;
  }
  const output = new Uint8Array(32);
  const words = [h0, h1, h2, h3, h4, h5, h6, h7];
  for (let i = 0; i < 8; i += 1) {
    output[i * 4] = (words[i] >>> 24) & 0xff;
    output[i * 4 + 1] = (words[i] >>> 16) & 0xff;
    output[i * 4 + 2] = (words[i] >>> 8) & 0xff;
    output[i * 4 + 3] = words[i] & 0xff;
  }
  return output;
}

function sha1Bytes(input) {
  const bytes = input instanceof Uint8Array ? input : Uint8Array.from(input);
  const paddedLength = ((bytes.length + 9 + 63) >> 6) << 6;
  const padded = new Uint8Array(paddedLength);
  padded.set(bytes);
  padded[bytes.length] = 0x80;
  writeBigEndian64(padded, paddedLength - 8, bytes.length * 8);
  let h0 = 0x67452301, h1 = 0xefcdab89, h2 = 0x98badcfe, h3 = 0x10325476, h4 = 0xc3d2e1f0;
  const w = new Uint32Array(80);
  for (let offset = 0; offset < paddedLength; offset += 64) {
    for (let i = 0; i < 16; i += 1) {
      const j = offset + i * 4;
      w[i] = ((padded[j] << 24) | (padded[j + 1] << 16) | (padded[j + 2] << 8) | padded[j + 3]) >>> 0;
    }
    for (let i = 16; i < 80; i += 1) w[i] = rotl(w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16], 1);
    let a = h0, b = h1, c = h2, d = h3, e = h4;
    for (let i = 0; i < 80; i += 1) {
      let f, k;
      if (i < 20) { f = (b & c) | (~b & d); k = 0x5a827999; }
      else if (i < 40) { f = b ^ c ^ d; k = 0x6ed9eba1; }
      else if (i < 60) { f = (b & c) | (b & d) | (c & d); k = 0x8f1bbcdc; }
      else { f = b ^ c ^ d; k = 0xca62c1d6; }
      const temp = (rotl(a, 5) + f + e + k + w[i]) >>> 0;
      e = d; d = c; c = rotl(b, 30); b = a; a = temp;
    }
    h0 = (h0 + a) >>> 0; h1 = (h1 + b) >>> 0; h2 = (h2 + c) >>> 0; h3 = (h3 + d) >>> 0; h4 = (h4 + e) >>> 0;
  }
  const output = new Uint8Array(20);
  const words = [h0, h1, h2, h3, h4];
  for (let i = 0; i < 5; i += 1) {
    output[i * 4] = (words[i] >>> 24) & 0xff;
    output[i * 4 + 1] = (words[i] >>> 16) & 0xff;
    output[i * 4 + 2] = (words[i] >>> 8) & 0xff;
    output[i * 4 + 3] = words[i] & 0xff;
  }
  return output;
}

function hmacSha1(keyBytes, messageBytes) {
  const blockSize = 64;
  const key = keyBytes.length > blockSize ? sha1Bytes(keyBytes) : keyBytes;
  const paddedKey = new Uint8Array(blockSize);
  paddedKey.set(key);
  const inner = new Uint8Array(blockSize + messageBytes.length);
  for (let i = 0; i < blockSize; i += 1) inner[i] = paddedKey[i] ^ 0x36;
  inner.set(messageBytes, blockSize);
  const innerHash = sha1Bytes(inner);
  const outer = new Uint8Array(blockSize + innerHash.length);
  for (let i = 0; i < blockSize; i += 1) outer[i] = paddedKey[i] ^ 0x5c;
  outer.set(innerHash, blockSize);
  return sha1Bytes(outer);
}

function decodeBase32(secret) {
  const normalized = String(secret || '').trim().replace(/\s+/g, '').replace(/-/g, '').toUpperCase().replace(/=+$/, '');
  if (!normalized) throw new Error('2FA TOTP 密钥为空');
  const bytes = [];
  let buffer = 0;
  let bits = 0;
  for (let i = 0; i < normalized.length; i += 1) {
    const index = BASE32_ALPHABET.indexOf(normalized[i]);
    if (index < 0) throw new Error('2FA TOTP 密钥包含无效的 Base32 字符');
    buffer = (buffer << 5) | index;
    bits += 5;
    if (bits >= 8) { bits -= 8; bytes.push((buffer >>> bits) & 0xff); }
  }
  return Uint8Array.from(bytes);
}

/** RFC 6238 TOTP (SHA-1 / 30s / 6 digits, the New API authenticator default). */
function generateTotpCode(secret, nowMs = Date.now(), periodSeconds = 30, digits = 6) {
  const key = decodeBase32(secret);
  const counter = Math.floor(nowMs / 1000 / periodSeconds);
  const message = new Uint8Array(8);
  writeBigEndian64(message, 0, counter);
  const digest = hmacSha1(key, message);
  const offset = digest[digest.length - 1] & 0x0f;
  const binary =
    ((digest[offset] & 0x7f) << 24) |
    ((digest[offset + 1] & 0xff) << 16) |
    ((digest[offset + 2] & 0xff) << 8) |
    (digest[offset + 3] & 0xff);
  return String(binary % 10 ** digits).padStart(digits, '0');
}

function bytesToBigInt(bytes) {
  let hex = '';
  for (let i = 0; i < bytes.length; i += 1) hex += bytes[i].toString(16).padStart(2, '0');
  return hex ? BigInt(`0x${hex}`) : 0n;
}

function bigIntToBytes(value, length) {
  const bytes = new Uint8Array(length);
  let remaining = value;
  for (let i = length - 1; i >= 0; i -= 1) {
    bytes[i] = Number(remaining & 0xffn);
    remaining >>= 8n;
  }
  if (remaining !== 0n) throw new Error('RSA 密文超出模长');
  return bytes;
}

function modPow(base, exponent, modulus) {
  let result = 1n;
  let current = base % modulus;
  let power = exponent;
  while (power > 0n) {
    if ((power & 1n) === 1n) result = (result * current) % modulus;
    power >>= 1n;
    if (power > 0n) current = (current * current) % modulus;
  }
  return result;
}

function xorBytes(left, right) {
  const output = new Uint8Array(left.length);
  for (let i = 0; i < left.length; i += 1) output[i] = left[i] ^ right[i];
  return output;
}

function mgf1Sha256(seed, maskLength) {
  const output = new Uint8Array(maskLength);
  let written = 0;
  let counter = 0;
  while (written < maskLength) {
    const input = new Uint8Array(seed.length + 4);
    input.set(seed, 0);
    input[seed.length] = (counter >>> 24) & 0xff;
    input[seed.length + 1] = (counter >>> 16) & 0xff;
    input[seed.length + 2] = (counter >>> 8) & 0xff;
    input[seed.length + 3] = counter & 0xff;
    const digest = sha256Bytes(input);
    const take = Math.min(digest.length, maskLength - written);
    output.set(digest.subarray(0, take), written);
    written += take;
    counter += 1;
  }
  return output;
}

function readDerElement(bytes, offset) {
  if (offset + 2 > bytes.length) throw new Error('DER 数据不完整');
  const tag = bytes[offset];
  const firstLength = bytes[offset + 1];
  let headerLength = 2;
  let length = 0;
  if (firstLength < 0x80) {
    length = firstLength;
  } else {
    const count = firstLength & 0x7f;
    if (count === 0 || count > 4 || offset + 2 + count > bytes.length) throw new Error('DER 长度编码无效');
    for (let i = 0; i < count; i += 1) length = length * 256 + bytes[offset + 2 + i];
    headerLength = 2 + count;
  }
  const contentStart = offset + headerLength;
  const contentEnd = contentStart + length;
  if (contentEnd > bytes.length) throw new Error('DER 数据长度越界');
  return { tag, contentStart, contentEnd, end: contentEnd };
}

function parseRsaSpki(der) {
  const outer = readDerElement(der, 0);
  if (outer.tag !== 0x30) throw new Error('站点公钥不是有效的 SPKI 结构');
  const algorithm = readDerElement(der, outer.contentStart);
  if (algorithm.tag !== 0x30) throw new Error('站点公钥缺少算法标识');
  const oid = readDerElement(der, algorithm.contentStart);
  const rsaOid = [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01];
  if (oid.tag !== 0x06 || oid.contentEnd - oid.contentStart !== rsaOid.length) throw new Error('站点公钥不是 RSA 公钥');
  for (let i = 0; i < rsaOid.length; i += 1) {
    if (der[oid.contentStart + i] !== rsaOid[i]) throw new Error('站点公钥不是 RSA 公钥');
  }
  const bitString = readDerElement(der, algorithm.end);
  if (bitString.tag !== 0x03 || der[bitString.contentStart] !== 0x00) throw new Error('站点公钥 BIT STRING 结构无效');
  const keySequence = readDerElement(der, bitString.contentStart + 1);
  if (keySequence.tag !== 0x30) throw new Error('站点公钥缺少 RSA 参数');
  const modulusElement = readDerElement(der, keySequence.contentStart);
  if (modulusElement.tag !== 0x02) throw new Error('站点公钥缺少模数');
  const exponentElement = readDerElement(der, modulusElement.end);
  if (exponentElement.tag !== 0x02) throw new Error('站点公钥缺少指数');
  const modulus = bytesToBigInt(der.subarray(modulusElement.contentStart, modulusElement.contentEnd));
  const exponent = bytesToBigInt(der.subarray(exponentElement.contentStart, exponentElement.contentEnd));
  if (modulus <= 0n || exponent <= 0n) throw new Error('站点公钥参数无效');
  return { modulus, exponent, modulusBytes: Math.ceil(modulus.toString(16).length / 2) };
}

function randomBytesFromHost(ctx, length) {
  if (!ctx.crypto || typeof ctx.crypto.randomHex !== 'function') throw new Error('沙箱缺少随机数能力，无法执行 RSA-OAEP 加密');
  const hex = String(ctx.crypto.randomHex(length)).trim();
  if (hex.length < length * 2 || !/^[0-9a-f]+$/i.test(hex.slice(0, length * 2))) throw new Error('沙箱随机数生成失败');
  const bytes = new Uint8Array(length);
  for (let i = 0; i < length; i += 1) bytes[i] = parseInt(hex.slice(i * 2, i * 2 + 2), 16);
  return bytes;
}

/**
 * Encrypt `password` with RSA-OAEP (SHA-256 / MGF1-SHA256) from an SPKI PEM.
 * Pure JS SHA-256 is used because the host `ctx.crypto.sha256` only hashes
 * UTF-8 text, while MGF1 must hash raw bytes.
 */
function encryptPasswordRsaOaep(password, publicKeyPem, ctx) {
  const pem = String(publicKeyPem || '').replace(/-----BEGIN [^-]+-----/g, '').replace(/-----END [^-]+-----/g, '').replace(/\s+/g, '');
  if (!pem) throw new Error('站点加密公钥为空');
  let der;
  try { der = base64ToBytes(pem); } catch (error) { throw new Error('站点加密公钥不是有效的 Base64 内容'); }
  const { modulus, exponent, modulusBytes } = parseRsaSpki(der);
  const hashLength = 32;
  if (modulusBytes < 2 * hashLength + 2) throw new Error('站点 RSA 公钥长度不足，无法执行 RSA-OAEP-SHA256 加密');
  const message = utf8Bytes(password);
  const maxMessageBytes = modulusBytes - 2 * hashLength - 2;
  if (message.length > maxMessageBytes) {
    throw new Error(
      `登录密码长度（${message.length} 字节）超过站点 RSA-OAEP 单块加密上限（${maxMessageBytes} 字节），站点可能要求 v2 混合加密；请缩短密码或改用「访问令牌」/「浏览器 Cookie」认证`,
    );
  }
  const labelHash = sha256Bytes(new Uint8Array(0));
  const dbLength = modulusBytes - hashLength - 1;
  const db = new Uint8Array(dbLength);
  db.set(labelHash, 0);
  const paddingLength = dbLength - labelHash.length - 1 - message.length;
  db[labelHash.length + paddingLength] = 0x01;
  db.set(message, labelHash.length + paddingLength + 1);
  const seed = randomBytesFromHost(ctx, hashLength);
  const maskedDb = xorBytes(db, mgf1Sha256(seed, dbLength));
  const maskedSeed = xorBytes(seed, mgf1Sha256(maskedDb, hashLength));
  const encoded = new Uint8Array(modulusBytes);
  encoded[0] = 0x00;
  encoded.set(maskedSeed, 1);
  encoded.set(maskedDb, 1 + hashLength);
  return bytesToBase64(bigIntToBytes(modPow(bytesToBigInt(encoded), exponent, modulus), modulusBytes));
}

// ---------------------------------------------------------------------------
// Cookies, headers and session storage
// ---------------------------------------------------------------------------

function parseCookieHeader(cookieHeader) {
  const map = new Map();
  for (const part of String(cookieHeader || '').split(';')) {
    const trimmed = part.trim();
    const eqIndex = trimmed.indexOf('=');
    if (eqIndex <= 0) continue;
    const name = trimmed.slice(0, eqIndex).trim();
    const value = trimmed.slice(eqIndex + 1).trim();
    if (name && value) map.set(name, value);
  }
  return map;
}

function serializeCookieMap(map) {
  return Array.from(map.entries()).map(([key, value]) => `${key}=${value}`).join('; ');
}

function applySetCookies(baseCookie, response) {
  const list =
    Array.isArray(response && response.setCookies) && response.setCookies.length > 0
      ? response.setCookies
      : response && response.headers && response.headers['set-cookie']
        ? [String(response.headers['set-cookie'])]
        : [];
  const map = parseCookieHeader(baseCookie);
  let changed = false;
  for (const rawLine of list) {
    const segments = String(rawLine || '').split(';');
    const firstPart = (segments[0] || '').trim();
    const eqIndex = firstPart.indexOf('=');
    if (eqIndex <= 0) continue;
    const name = firstPart.slice(0, eqIndex).trim();
    const value = firstPart.slice(eqIndex + 1).trim();
    if (!name) continue;
    const attributes = segments.slice(1).map((item) => item.trim().toLowerCase());
    const expired = attributes.some((item) => item === 'max-age=0' || item.startsWith('max-age=-'));
    if (!value || expired) {
      if (map.delete(name)) changed = true;
      continue;
    }
    if (map.get(name) !== value) { map.set(name, value); changed = true; }
  }
  return { cookie: serializeCookieMap(map), changed };
}

function extractCookies(response) { return applySetCookies('', response).cookie; }

async function readSession(ctx, baseUrl) {
  const raw = await ctx.storage.get(SESSION_KEY);
  if (!raw) return null;
  const parsed = parseJsonSafe(raw);
  if (!isRecord(parsed)) return null;
  if (parsed.baseUrl && parsed.baseUrl !== baseUrl) return null;
  if (!parsed.cookie && !parsed.accessToken) return null;
  return parsed;
}

async function saveSession(ctx, session) { await ctx.storage.set(SESSION_KEY, session); }

function buildSiteHeaders(baseUrl, refererPath) {
  return {
    Accept: 'application/json, text/plain, */*',
    'Accept-Language': 'zh-CN,zh;q=0.9,en;q=0.8',
    'User-Agent': DEFAULT_USER_AGENT,
    Origin: baseUrl,
    Referer: joinUrl(baseUrl, refererPath || '/console'),
  };
}

/** Fan out one user id across every One-API / New-API family header name. */
function buildCompatUserIdHeaders(userId) {
  const value = userId === null || userId === undefined ? '' : String(userId).trim();
  if (!value) return {};
  const headers = {};
  for (const name of COMPAT_USER_ID_HEADERS) headers[name] = value;
  // Rix API 6.x rejects non-numeric Rix-Api-User values; only send it for digits.
  if (NUMERIC_USER_ID_PATTERN.test(value)) headers['Rix-Api-User'] = value;
  return headers;
}

function buildAuthHeaders(baseUrl, session, refererPath) {
  const headers = { ...buildSiteHeaders(baseUrl, refererPath) };
  const sessionUserAgent = validUserAgent(session && session.userAgent);
  if (sessionUserAgent) headers['User-Agent'] = sessionUserAgent;
  if (session && session.mode === 'dashboard' && session.accessToken) {
    headers.Authorization = `Bearer ${session.accessToken}`;
    if (session.refreshCookie) headers.Cookie = session.refreshCookie;
  } else if (session && (session.authType === 'token' || session.mode === 'token')) {
    headers.Authorization = `Bearer ${session.accessToken}`;
  } else if (session && session.cookie) {
    headers.Cookie = session.cookie;
  }
  if (session && session.userId) Object.assign(headers, buildCompatUserIdHeaders(session.userId));
  return headers;
}

async function syncResponseCookies(ctx, session, response) {
  if (!session || session.authType === 'token' || session.mode === 'token') return session;
  if (session.mode === 'dashboard') {
    const updated = applySetCookies(session.refreshCookie || '', response);
    if (!updated.changed) return session;
    const nextSession = { ...session, refreshCookie: updated.cookie, updatedAt: Date.now() };
    if (!nextSession.transient) await saveSession(ctx, nextSession);
    return nextSession;
  }
  const updated = applySetCookies(session.cookie || '', response);
  if (!updated.changed || !updated.cookie) return session;
  const nextSession = { ...session, cookie: updated.cookie, updatedAt: Date.now() };
  if (!nextSession.transient) await saveSession(ctx, nextSession);
  return nextSession;
}

// ---------------------------------------------------------------------------
// CF auto-solve (Turnstile token + Cloudflare full-page cf_clearance)
// ---------------------------------------------------------------------------

// Per-run state: sandbox scripts are evaluated fresh for every run. A fresh
// cf_clearance + userAgent pair is reused from ctx.storage across runs.
const cfClearanceState = { baseUrl: '', cookie: '', userAgent: '' };
const CF_CLEARANCE_KEY = 'newapi_cf_clearance_v1';
const CF_CLEARANCE_MAX_AGE_MS = 24 * 60 * 60 * 1000;
let cfClearanceLoadedBase = '';
const siteHttpClients = new Map();

function solverIsUsable(ctx, methodName = 'solveTurnstile') {
  return !isPreviewTrigger(ctx) && Boolean(ctx && ctx.captcha && typeof ctx.captcha[methodName] === 'function');
}

/** Safely set or replace one query parameter while keeping the rest and any hash. */
function withQueryParam(url, key, value) {
  const text = String(url || '');
  const hashIndex = text.indexOf('#');
  const beforeHash = hashIndex >= 0 ? text.slice(0, hashIndex) : text;
  const hashPart = hashIndex >= 0 ? text.slice(hashIndex) : '';
  const queryIndex = beforeHash.indexOf('?');
  const base = queryIndex >= 0 ? beforeHash.slice(0, queryIndex) : beforeHash;
  const query = queryIndex >= 0 ? beforeHash.slice(queryIndex + 1) : '';
  const encodedValue = encodeURIComponent(String(value === undefined || value === null ? '' : value));
  const paramName = String(key || '');
  let replaced = false;
  const pairs = query.split('&').filter((pair) => pair.length > 0).map((pair) => {
    const eqIndex = pair.indexOf('=');
    const rawName = eqIndex >= 0 ? pair.slice(0, eqIndex) : pair;
    let decodedName = rawName;
    try { decodedName = decodeURIComponent(rawName); } catch (error) { decodedName = rawName; }
    if (decodedName === paramName) {
      replaced = true;
      return `${rawName}=${encodedValue}`;
    }
    return pair;
  });
  if (!replaced) pairs.push(`${encodeURIComponent(paramName)}=${encodedValue}`);
  return `${base}?${pairs.join('&')}${hashPart}`;
}

function redactUrlForLog(url) {
  return String(url || '').replace(/([?&]turnstile=)[^&#]+/gi, '$1***');
}

function normalizeClearanceBaseUrl(baseUrl) {
  return String(baseUrl || '').trim().replace(/\/+$/, '');
}

function clearanceCookieFromSolution(solution) {
  if (!isRecord(solution)) return '';
  const cookie = typeof solution.cookie === 'string' ? solution.cookie.trim() : '';
  if (cookie) return cookie;
  const value = typeof solution.value === 'string' ? solution.value.trim() : '';
  if (!value) return '';
  const name = typeof solution.name === 'string' && solution.name.trim() ? solution.name.trim() : 'cf_clearance';
  return `${name}=${value}`;
}

async function ensureCfClearanceLoaded(ctx, baseUrl) {
  if (isPreviewTrigger(ctx)) return;
  const normalizedBase = normalizeClearanceBaseUrl(baseUrl);
  if (!normalizedBase || cfClearanceLoadedBase === normalizedBase) return;
  cfClearanceLoadedBase = normalizedBase;
  let raw;
  try {
    raw = await ctx.storage.get(CF_CLEARANCE_KEY);
  } catch (error) {
    ctx.log('读取 CF 整页挑战缓存失败（忽略）:', errorMessage(error));
    return;
  }
  const cached = parseJsonSafe(raw);
  if (!isRecord(cached)) return;
  if (normalizeClearanceBaseUrl(cached.baseUrl) !== normalizedBase) return;
  const cookie = typeof cached.cookie === 'string' ? cached.cookie.trim() : '';
  const userAgent = typeof cached.userAgent === 'string' ? cached.userAgent.trim() : '';
  const updatedAt = Number(cached.updatedAt);
  if (!cookie || !userAgent || !Number.isFinite(updatedAt)) return;
  const now = Date.now();
  if (updatedAt > now + 5 * 60 * 1000) return;
  if (now - updatedAt > CF_CLEARANCE_MAX_AGE_MS) return;
  cfClearanceState.baseUrl = normalizedBase;
  cfClearanceState.cookie = cookie;
  cfClearanceState.userAgent = userAgent;
}

async function clearCfClearanceState(ctx) {
  cfClearanceState.baseUrl = '';
  cfClearanceState.cookie = '';
  cfClearanceState.userAgent = '';
  if (!ctx || isPreviewTrigger(ctx)) return;
  try {
    await ctx.storage.delete(CF_CLEARANCE_KEY);
  } catch (error) {
    ctx.log('清理 CF 整页挑战缓存失败（忽略）:', errorMessage(error));
  }
}

async function writeCfClearanceState(ctx, baseUrl, solution, userAgentFallback) {
  const normalizedBase = normalizeClearanceBaseUrl(baseUrl);
  const cookie = clearanceCookieFromSolution(solution);
  if (!normalizedBase || !cookie) return;
  const solutionUserAgent = solution && typeof solution.userAgent === 'string' ? solution.userAgent.trim() : '';
  const fallbackUserAgent = typeof userAgentFallback === 'string' ? userAgentFallback.trim() : '';
  const userAgent = solutionUserAgent || fallbackUserAgent;
  cfClearanceState.baseUrl = normalizedBase;
  cfClearanceState.cookie = cookie;
  cfClearanceState.userAgent = userAgent;
  if (isPreviewTrigger(ctx) || !userAgent) return;
  try {
    await ctx.storage.set(CF_CLEARANCE_KEY, {
      baseUrl: normalizedBase,
      cookie,
      userAgent,
      updatedAt: Date.now(),
    });
  } catch (error) {
    ctx.log('写入 CF 整页挑战缓存失败（忽略）:', errorMessage(error));
  }
}

function applyCfClearanceHeaders(baseUrl, headers) {
  const nextHeaders = { ...(headers || {}) };
  const normalizedBase = normalizeClearanceBaseUrl(baseUrl);
  if (!normalizedBase || cfClearanceState.baseUrl !== normalizedBase) return nextHeaders;
  if (cfClearanceState.cookie) {
    let cookieKey = '';
    for (const key of Object.keys(nextHeaders)) {
      if (key.toLowerCase() === 'cookie') { cookieKey = key; break; }
    }
    for (const key of Object.keys(nextHeaders)) {
      if (key.toLowerCase() === 'cookie' && key !== cookieKey) delete nextHeaders[key];
    }
    const merged = parseCookieHeader(cookieKey ? nextHeaders[cookieKey] : '');
    const clearanceMap = parseCookieHeader(cfClearanceState.cookie);
    for (const [name, value] of clearanceMap.entries()) merged.set(name, value);
    const serialized = serializeCookieMap(merged);
    if (serialized) {
      if (cookieKey) nextHeaders[cookieKey] = serialized;
      else nextHeaders.Cookie = serialized;
    }
  }
  if (cfClearanceState.userAgent) {
    for (const key of Object.keys(nextHeaders)) {
      if (key.toLowerCase() === 'user-agent') delete nextHeaders[key];
    }
    nextHeaders['User-Agent'] = cfClearanceState.userAgent;
  }
  return nextHeaders;
}

function isCloudflareChallengeResponse(res) {
  if (!res) return false;
  const headers = isRecord(res.headers) ? res.headers : {};
  for (const key of Object.keys(headers)) {
    if (key.toLowerCase() === 'cf-mitigated' && /challenge/i.test(String(headers[key] || ''))) return true;
  }
  const status = Number(res.status);
  if (status !== 200 && status !== 403 && status !== 503) return false;
  const body = String(res.body || '');
  if (!looksLikeHtml(body)) return false;
  return /cf-chl|challenge-platform|_cf_chl_|challenges\.cloudflare\.com|just a moment|attention required|checking your browser|请稍候/i.test(body);
}

function createSiteHttp(ctx, baseUrl) {
  const siteBase = String(baseUrl || '');
  const cfMode = getCfClearanceMode(ctx);
  let cfClearancePrewarmed = false;
  async function prewarmCfClearance() {
    if (isPreviewTrigger(ctx)) {
      throw new Error('当前站点已配置强制预先通过 CF 整页挑战，预览模式不会调用 CF 自动求解服务，请保存并启用任务后重试');
    }
    if (!solverIsUsable(ctx, 'solveCfClearance')) {
      throw new Error('当前站点已配置强制预先通过 CF 整页挑战，但 CF 自动求解未启用或不可用，请在定时任务页配置并启用「CF 自动求解」后重试');
    }
    let solution;
    try {
      solution = await ctx.captcha.solveCfClearance({ url: joinUrl(siteBase, '/login') });
    } catch (error) {
      const reason = errorMessage(error);
      const proxyHint = /ERROR_PROXY_REQUIRED|proxy is required/i.test(reason)
        ? '；请在任务页「CF 自动求解」中选择可用的 HTTP 出口代理后重试'
        : '';
      throw new Error(`预求解 CF 整页挑战失败：${reason}${proxyHint}`);
    }
    await writeCfClearanceState(ctx, siteBase, solution, solution && solution.userAgent);
    ctx.log(`CF 整页挑战预求解完成（${siteBase}）`);
  }
  async function send(method, url, body, init) {
    await ensureCfClearanceLoaded(ctx, siteBase);
    if (cfMode === 'always' && !cfClearancePrewarmed) {
      if (cfClearanceState.cookie) {
        cfClearancePrewarmed = true;
      } else {
        await prewarmCfClearance();
        cfClearancePrewarmed = true;
      }
    }
    const requestInit = { ...(init || {}) };
    requestInit.headers = applyCfClearanceHeaders(siteBase, requestInit.headers);
    if (method === 'POST') return await ctx.http.post(url, body, requestInit);
    return await ctx.http.get(url, requestInit);
  }
  async function request(method, url, body, init) {
    let res = await send(method, url, body, init);
    if (!siteBase) return res;
    let solveCount = 0;
    while (isCloudflareChallengeResponse(res) && solveCount < 2) {
      if (cfMode === 'off') break;
      if (cfClearanceState.cookie) await clearCfClearanceState(ctx);
      if (!solverIsUsable(ctx, 'solveCfClearance')) break;
      let solution;
      try {
        solution = await ctx.captcha.solveCfClearance({ url: joinUrl(siteBase, '/login') });
      } catch (error) {
        const reason = errorMessage(error);
        const proxyHint = /ERROR_PROXY_REQUIRED|proxy is required/i.test(reason)
          ? '；请在任务页「CF 自动求解」中选择可用的 HTTP 出口代理后重试'
          : '';
        throw new Error(`站点触发 Cloudflare 整页挑战，CF 自动求解失败：${reason}${proxyHint}`);
      }
      await writeCfClearanceState(ctx, siteBase, solution, solution && solution.userAgent);
      ctx.log(`CF 整页挑战求解完成（${siteBase}）`);
      solveCount += 1;
      res = await send(method, url, body, init);
    }
    if (isCloudflareChallengeResponse(res) && solveCount >= 2) {
      if (cfClearanceState.cookie) await clearCfClearanceState(ctx);
      throw new Error(`站点触发 Cloudflare 整页挑战，CF 自动求解后仍被拦截（HTTP ${res.status}）`);
    }
    return res;
  }
  return {
    get: (url, init) => request('GET', url, undefined, init),
    post: (url, body, init) => request('POST', url, body, init),
  };
}

function siteHttp(ctx, baseUrl) {
  const key = String(baseUrl || '');
  if (siteHttpClients.has(key)) return siteHttpClients.get(key);
  const client = createSiteHttp(ctx, baseUrl);
  siteHttpClients.set(key, client);
  return client;
}

function resolveTurnstileSiteKey(ctx, siteInfo) {
  const configured = String((ctx && ctx.form && ctx.form.turnstileSiteKey) || '').trim();
  if (configured) return configured;
  const status = siteInfo && siteInfo.status ? siteInfo.status : null;
  return status && typeof status.turnstile_site_key === 'string' ? status.turnstile_site_key.trim() : '';
}

async function solveTurnstileFor(ctx, siteInfo, purposeLabel) {
  if (isPreviewTrigger(ctx)) {
    throw new Error('预览模式不会调用 CF 自动求解服务，无法自动完成 Turnstile 人机验证；请保存并启用任务后重试，或改用「访问令牌」或「浏览器 Cookie」认证');
  }
  if (!solverIsUsable(ctx, 'solveTurnstile')) {
    throw new Error('当前无法调用 CF 自动求解服务，无法自动完成 Turnstile 人机验证（请在定时任务页配置并启用「CF 自动求解」，或改用「访问令牌」或「浏览器 Cookie」认证）');
  }
  const sitekey = resolveTurnstileSiteKey(ctx, siteInfo);
  if (!sitekey) {
    throw new Error('站点已开启 Turnstile 人机验证，但缺少 Turnstile Site Key，无法自动求解；可在高级设置手动填写 Turnstile Site Key，或改用「访问令牌」或「浏览器 Cookie」认证');
  }
  let result;
  try {
    result = await ctx.captcha.solveTurnstile({ url: joinUrl(siteInfo.baseUrl, '/login'), sitekey });
  } catch (error) {
    throw new Error(`CF 自动求解失败（Turnstile）：${errorMessage(error)}`);
  }
  const token = isRecord(result) && typeof result.token === 'string' ? result.token.trim() : '';
  if (!token) throw new Error('CF 自动求解失败（Turnstile）：求解服务未返回 Turnstile token');
  const comboClearance = isRecord(result) ? result.cfClearance : null;
  const comboUserAgent = isRecord(result) && typeof result.userAgent === 'string' ? result.userAgent.trim() : '';
  if (isRecord(comboClearance) && (comboClearance.cookie || comboClearance.value) && comboUserAgent) {
    await writeCfClearanceState(ctx, siteInfo.baseUrl, comboClearance, comboUserAgent);
  }
  ctx.log(`CF 自动求解完成（${purposeLabel}）`);
  return token;
}

// ---------------------------------------------------------------------------
// Site status probing
// ---------------------------------------------------------------------------

async function fetchSiteStatus(ctx, baseUrl) {
  try {
    const res = await siteHttp(ctx, baseUrl).get(joinUrl(baseUrl, '/api/status'), { headers: buildSiteHeaders(baseUrl, '/login') });
    const data = parseJsonSafe(res.body);
    if (isRecord(data) && data.success !== false && isRecord(data.data)) return data.data;
    return null;
  } catch (error) {
    ctx.log('读取站点 /api/status 失败（忽略，继续执行）:', errorMessage(error));
    return null;
  }
}

function resolveQuotaPerUnit(ctx, status) {
  const formValue = Number(ctx.form.quotaPerUnit);
  if (Number.isFinite(formValue) && formValue > 0) return formValue;
  const statusValue = Number(status && status.quota_per_unit);
  if (Number.isFinite(statusValue) && statusValue > 0) return statusValue;
  return DEFAULT_QUOTA_PER_UNIT;
}

function resolveSiteProtocol(form, status) {
  const configured = String((form && form.siteProtocol) || 'auto').trim().toLowerCase();
  if (configured !== 'auto' && SUPPORTED_PROTOCOLS.includes(configured)) return configured;
  if (status) {
    if (typeof status.check_in_enabled === 'boolean') return 'veloera';
    const systemName = String(status.system_name || '').toLowerCase();
    if (systemName.includes('anyrouter')) return 'anyrouter';
    if (systemName.includes('wong')) return 'wong';
  }
  return 'auto';
}

function statusSaysCheckinDisabled(status) {
  if (!isRecord(status)) return false;
  return status.checkin_enabled === false || status.check_in_enabled === false || status.enable_checkin === false;
}

async function createSiteInfo(ctx) {
  const baseUrl = normalizeBaseUrl(ctx.form.baseUrl);
  const status = await fetchSiteStatus(ctx, baseUrl);
  return { baseUrl, status, quotaPerUnit: resolveQuotaPerUnit(ctx, status), protocol: resolveSiteProtocol(ctx.form, status) };
}

// ---------------------------------------------------------------------------
// Session engine: login, 2FA, Dashboard AuthBundle, refresh, logout
// ---------------------------------------------------------------------------

function parseDashboardAuthBundle(body, nowMs = Date.now()) {
  const data = isRecord(body) ? body.data : undefined;
  const recognizable =
    isRecord(data) &&
    (['access_token', 'token_type', 'access_expires_at'].some((field) => hasOwn(data, field)) ||
      (isRecord(data.session) && (hasOwn(data.session, 'sid') || hasOwn(data.session, 'current'))));
  if (!isRecord(body) || body.success !== true || !isRecord(data)) {
    return recognizable ? { kind: 'malformed' } : { kind: 'unrelated' };
  }
  const token = typeof data.access_token === 'string' ? data.access_token.trim() : '';
  const expiresAt = data.access_expires_at;
  const session = data.session;
  const sessionId = isRecord(session) && typeof session.sid === 'string' ? session.sid.trim() : '';
  if (
    data.token_type !== 'Bearer' || !token || typeof expiresAt !== 'number' || !Number.isFinite(expiresAt) ||
    expiresAt <= nowMs / 1000 || !isRecord(data.user) || !isRecord(session) || !sessionId || session.current !== true
  ) {
    return recognizable ? { kind: 'malformed' } : { kind: 'unrelated' };
  }
  return { kind: 'valid', bundle: { token, expiresAt, sessionId, user: data.user } };
}

function buildSessionFromAuthResponse(baseUrl, res, data, usernameFallback) {
  const bundle = parseDashboardAuthBundle(data, Date.now());
  if (bundle.kind === 'malformed') throw new Error('登录响应格式异常：新版 Dashboard 会话信息不完整');
  if (bundle.kind === 'valid') {
    const bundleUser = isRecord(bundle.bundle.user) ? bundle.bundle.user : {};
    const session = {
      authType: 'password',
      mode: 'dashboard',
      baseUrl,
      accessToken: bundle.bundle.token,
      expiresAt: bundle.bundle.expiresAt,
      sessionId: bundle.bundle.sessionId,
      refreshCookie: extractCookies(res),
      userId: bundleUser.id !== undefined && bundleUser.id !== null ? String(bundleUser.id) : '',
      username: String(bundleUser.username || bundleUser.display_name || usernameFallback || ''),
      updatedAt: Date.now(),
    };
    return { session, user: bundleUser };
  }
  const payload = isRecord(data) && isRecord(data.data) ? data.data : {};
  const cookie = extractCookies(res);
  if (!cookie || !cookie.includes('=')) throw new Error('登录成功，但响应中未返回会话 Cookie');
  const userId = payload.id !== undefined && payload.id !== null ? String(payload.id) : '';
  const session = {
    authType: 'password',
    mode: 'cookie',
    baseUrl,
    cookie,
    userId,
    username: String(payload.username || payload.display_name || usernameFallback || (userId ? `ID ${userId}` : '')),
    updatedAt: Date.now(),
  };
  return { session, user: payload };
}

async function fetchLoginEncryptionKey(ctx, baseUrl) {
  const url = joinUrl(baseUrl, LOGIN_ENCRYPTION_KEY_PATH);
  let res;
  try { res = await siteHttp(ctx, baseUrl).get(url, { headers: buildSiteHeaders(baseUrl, '/login') }); } catch (error) {
    throw new Error(`站点启用了登录密码加密，但获取加密公钥失败：${errorMessage(error)}`);
  }
  const data = parseJsonSafe(res.body);
  const key = isRecord(data) && isRecord(data.data) ? data.data : null;
  if (!res.ok || !isRecord(data) || data.success !== true || !key || typeof key.kid !== 'string' || !key.kid || typeof key.public_key !== 'string' || !key.public_key.trim()) {
    throw new Error('站点启用了登录密码加密，但获取加密公钥失败（/api/user/login/encryption-key 响应无效）');
  }
  return { kid: key.kid, publicKey: key.public_key };
}

async function finishVerificationResponse(ctx, baseUrl, res, usernameFallback, stageLabel) {
  const data = parseJsonSafe(res.body);
  if (!res.ok || !isRecord(data)) throw new Error(`${stageLabel}失败：${describeFailure(classifyResponseFailure(res, data))}`);
  if (data.success !== true) {
    const message = extractApiMessage(data, res);
    if (isTurnstileMessage(message)) throw new Error(`${stageLabel}失败：${message}（请在定时任务页配置并启用「CF 自动求解」，或改用「访问令牌」或「浏览器 Cookie」认证）`);
    throw new Error(`${stageLabel}失败：${message}`);
  }
  const built = buildSessionFromAuthResponse(baseUrl, res, data, usernameFallback);
  await saveSession(ctx, built.session);
  ctx.log(`${stageLabel}成功，模式:`, built.session.mode, '用户 ID:', built.session.userId);
  return built;
}

async function submitLoginTwoFactor(ctx, baseUrl, responseData, usernameFallback) {
  const totpSecret = String((ctx.form && ctx.form.totpSecret) || '').trim();
  const flowToken = typeof responseData.flow_token === 'string' ? responseData.flow_token.trim() : '';
  if (responseData.require_verification === true) {
    const methods = responseData.methods;
    const methodsValid =
      Array.isArray(methods) &&
      methods.every((method) => isRecord(method) && typeof method.method === 'string' && typeof method.available === 'boolean');
    if (!flowToken || !methodsValid) throw new Error('登录失败：站点要求额外验证，但验证流程响应格式异常');
    const hasTwoFactor = methods.some((method) => method.method === '2fa' && method.available === true);
    if (!hasTwoFactor) {
      if (methods.some((method) => method.method === 'passkey' && method.available === true)) {
        throw new Error('登录失败：该账号仅支持 Passkey 验证，无法自动完成登录，请在「认证方式」中选择「访问令牌」或「浏览器 Cookie」');
      }
      throw new Error('登录失败：站点要求额外验证，但未提供可用的 2FA 验证方式');
    }
    if (!totpSecret) throw new Error('登录失败：该账号开启了登录两步验证（2FA），请在表单中填写「2FA TOTP 密钥」后重试');
    const verifyUrl = joinUrl(baseUrl, '/api/user/login/verify');
    ctx.log('提交 2FA 动态验证码:', verifyUrl);
    const verifyRes = await siteHttp(ctx, baseUrl).post(
      verifyUrl,
      { code: generateTotpCode(totpSecret, Date.now()), method: '2fa', flow_token: flowToken },
      { headers: buildSiteHeaders(baseUrl, '/login') },
    );
    return await finishVerificationResponse(ctx, baseUrl, verifyRes, usernameFallback, '2FA 验证');
  }
  if (!totpSecret) throw new Error('登录失败：该账号开启了登录两步验证（2FA），请在表单中填写「2FA TOTP 密钥」后重试');
  const verifyUrl = joinUrl(baseUrl, '/api/user/login/2fa');
  ctx.log('提交旧版 2FA 动态验证码:', verifyUrl);
  const body = flowToken ? { code: generateTotpCode(totpSecret, Date.now()), flow_token: flowToken } : { code: generateTotpCode(totpSecret, Date.now()) };
  const verifyRes = await siteHttp(ctx, baseUrl).post(verifyUrl, body, { headers: buildSiteHeaders(baseUrl, '/login') });
  return await finishVerificationResponse(ctx, baseUrl, verifyRes, usernameFallback, '2FA 验证');
}

async function performLogin(ctx, siteInfo) {
  const baseUrl = siteInfo.baseUrl;
  const username = String(ctx.form.username || '').trim();
  const password = String(ctx.form.password || '');
  if (!username) throw new Error('请先填写登录账号');
  if (!password) throw new Error('请先填写登录密码');
  const status = siteInfo.status || null;
  if (status && status.password_login_enabled === false) {
    throw new Error('该站点已关闭密码登录（password_login_enabled=false），请在「认证方式」中选择「访问令牌」或「浏览器 Cookie」');
  }
  const statusTurnstile = Boolean(status && status.turnstile_check === true);
  const powConfig = resolvePowConfig(ctx);
  const plan = resolveChallengePlan(ctx, siteInfo, 'login');
  let turnstileToken = '';
  if (plan.needTurnstile) {
    if (isPreviewTrigger(ctx)) {
      throw new Error('预览模式不会调用 CF 自动求解服务，无法自动完成 Turnstile 人机验证；请保存并启用任务后重试，或改用「访问令牌」或「浏览器 Cookie」认证');
    }
    if (!solverIsUsable(ctx, 'solveTurnstile')) {
      const reason = plan.strictTurnstile || statusTurnstile
        ? '该站点已开启 Turnstile 人机验证，无法自动完成密码登录'
        : '当前无法调用 CF 自动求解服务，无法自动完成 Turnstile 人机验证';
      throw new Error(`${reason}（请在定时任务页配置并启用「CF 自动求解」，或改用「访问令牌」或「浏览器 Cookie」认证）`);
    }
    turnstileToken = await solveTurnstileFor(ctx, siteInfo, '登录');
  }
  let payload = { username, password };
  if (status && status.password_login_encryption_enabled === true) {
    const keyInfo = await fetchLoginEncryptionKey(ctx, baseUrl);
    const encryptedPassword = encryptPasswordRsaOaep(password, keyInfo.publicKey, ctx);
    payload = { username, password_encrypted: encryptedPassword, encryption_key_id: keyInfo.kid };
    ctx.log('已使用站点公钥完成登录密码 RSA-OAEP-SHA256 加密');
  }
  let powSolution = null;
  if (plan.needPow) {
    const acquired = await acquirePowSolution(ctx, siteInfo, null, 'login', powConfig);
    if (acquired.status === 'not_found') {
      if (plan.strictPow) throw new Error(`获取 PoW 挑战失败：${acquired.message}`);
      ctx.log('站点未提供 PoW 挑战接口，跳过 PoW 继续登录:', acquired.message);
    } else if (acquired.status === 'auth_required') {
      throw new Error(`获取 PoW 挑战失败：${acquired.message}`);
    } else {
      powSolution = acquired;
    }
  }
  const baseLoginUrl = joinUrl(baseUrl, String(ctx.form.loginPath || '').trim() || DEFAULT_LOGIN_PATH);
  const baseLoginHeaders = buildSiteHeaders(baseUrl, '/login');
  let prepared = applyChallengeToRequest(baseLoginUrl, payload, baseLoginHeaders, turnstileToken, powSolution, powConfig);
  let loginUrl = prepared.url;
  let loginBody = prepared.body;
  let loginHeaders = prepared.headers;
  ctx.log('发起登录请求:', redactUrlForLog(loginUrl));
  let res = await siteHttp(ctx, baseUrl).post(loginUrl, loginBody, { headers: loginHeaders });
  let data = parseJsonSafe(res.body);
  const loginSucceeded = (response, responseBody) =>
    Boolean(response && response.ok) && isRecord(responseBody) && responseBody.success === true;
  let turnstileRetried = false;
  let powRetries = 0;
  while (!loginSucceeded(res, data)) {
    if (getChallengeMode(ctx) === 'off') break;
    if (!isRecord(data)) break;
    const failureMessage = extractApiMessage(data, res);
    const powMode = String((status && status.pow_mode) || '').trim().toLowerCase();
    const canRetryTurnstile = isTurnstileMessage(failureMessage) && plan.allowTurnstileRetry && !turnstileRetried;
    const solverAvailable = solverIsUsable(ctx, 'solveTurnstile');
    const retryWithPowFromTurnstile = canRetryTurnstile && !solverAvailable &&
      getChallengeMode(ctx) === 'auto' && Boolean(status && status.pow_enabled === true) &&
      powMode === 'fallback' && powRetries < 2;
    let retryLogMessage = '';
    if (canRetryTurnstile && solverAvailable) {
      turnstileRetried = true;
      turnstileToken = await solveTurnstileFor(ctx, siteInfo, '登录');
      if (powSolution || plan.needPow) {
        const refreshed = await acquirePowSolution(ctx, siteInfo, null, 'login', powConfig);
        if (refreshed.status !== 'ok') throw new Error(`获取 PoW 挑战失败：${refreshed.message}`);
        powSolution = refreshed;
      }
      retryLogMessage = '登录提示 Turnstile 校验失败，重新求解后重试:';
    } else if (
      retryWithPowFromTurnstile ||
      (!canRetryTurnstile && isPowMessage(failureMessage) && plan.allowPowRetry && powRetries < 2)
    ) {
      powRetries += 1;
      if (turnstileToken) {
        if (plan.allowTurnstileRetry && solverAvailable && !turnstileRetried) {
          turnstileRetried = true;
          turnstileToken = await solveTurnstileFor(ctx, siteInfo, '登录');
        } else if (!plan.needTurnstile) {
          turnstileToken = '';
        } else {
          break;
        }
      }
      const refreshed = await acquirePowSolution(ctx, siteInfo, null, 'login', powConfig);
      if (refreshed.status !== 'ok') throw new Error(`获取 PoW 挑战失败：${refreshed.message}`);
      powSolution = refreshed;
      retryLogMessage = '登录提示 PoW 校验失败，重新获取挑战并计算后重试:';
    } else {
      break;
    }
    prepared = applyChallengeToRequest(baseLoginUrl, payload, baseLoginHeaders, turnstileToken, powSolution, powConfig);
    loginUrl = prepared.url;
    loginBody = prepared.body;
    loginHeaders = prepared.headers;
    ctx.log(retryLogMessage, redactUrlForLog(loginUrl));
    res = await siteHttp(ctx, baseUrl).post(loginUrl, loginBody, { headers: loginHeaders });
    data = parseJsonSafe(res.body);
  }
  if (!res.ok || !isRecord(data)) throw new Error(`登录失败：${describeFailure(classifyResponseFailure(res, data))}`);
  if (data.success !== true) {
    const message = extractApiMessage(data, res);
    if (isTurnstileMessage(message)) throw new Error(`登录失败：${message}。站点触发了人机验证，请在定时任务页配置并启用「CF 自动求解」，或改用「访问令牌」或「浏览器 Cookie」认证`);
    if (res.status === 429 || isRateLimitedMessage(message)) throw new Error(`登录失败：${message || '请求过于频繁'}，请稍后重试`);
    throw new Error(`登录失败：${message}`);
  }
  const responseData = isRecord(data.data) ? data.data : null;
  const bundleAttempt = parseDashboardAuthBundle(data, Date.now());
  if (bundleAttempt.kind === 'malformed') throw new Error('登录失败：登录响应格式异常（新版 Dashboard 会话信息不完整）');
  if (bundleAttempt.kind !== 'valid' && responseData && (responseData.require_verification === true || responseData.require_2fa === true)) {
    return await submitLoginTwoFactor(ctx, baseUrl, responseData, username);
  }
  if (bundleAttempt.kind === 'unrelated' && !(responseData && responseData.id !== undefined && responseData.id !== null)) {
    throw new Error('登录失败：登录响应缺少用户信息');
  }
  const built = buildSessionFromAuthResponse(baseUrl, res, data, username);
  await saveSession(ctx, built.session);
  ctx.log('登录成功，模式:', built.session.mode, '用户 ID:', built.session.userId, '用户名:', built.session.username);
  return built;
}

async function performLogout(ctx, existingSession) {
  const authType = getAuthType(ctx);
  if (authType !== 'password') {
    await ctx.storage.delete(SESSION_KEY);
    return;
  }
  let baseUrl = '';
  try { baseUrl = normalizeBaseUrl(ctx.form.baseUrl); } catch (error) { baseUrl = ''; }
  const session = existingSession !== undefined ? existingSession : baseUrl ? await readSession(ctx, baseUrl) : null;
  const client = baseUrl ? siteHttp(ctx, baseUrl) : ctx.http;
  if (baseUrl && session) {
    let loggedOut = false;
    if (session.mode === 'dashboard' && session.sessionId) {
      const url = joinUrl(baseUrl, DASHBOARD_LOGOUT_PATH);
      const headers = { ...buildAuthHeaders(baseUrl, session, '/console'), 'X-Auth-Session': String(session.sessionId) };
      ctx.log('发起退出 Dashboard 会话请求:', url);
      try {
        const res = await client.post(url, {}, { headers });
        if (res.ok) { loggedOut = true; ctx.log('已退出旧会话'); }
        else ctx.log(`退出 Dashboard 会话返回 HTTP ${res.status}，尝试备用退出接口`);
      } catch (error) {
        ctx.log('退出 Dashboard 会话请求异常，尝试备用退出接口:', errorMessage(error));
      }
    }
    if (!loggedOut) {
      const logoutUrl = joinUrl(baseUrl, String(ctx.form.logoutPath || '').trim() || DEFAULT_LOGOUT_PATH);
      ctx.log('发起退出登录请求:', logoutUrl);
      try {
        let res = await client.get(logoutUrl, { headers: buildAuthHeaders(baseUrl, session, '/console') });
        if (res.status === 405) res = await client.post(logoutUrl, {}, { headers: buildAuthHeaders(baseUrl, session, '/console') });
        if (res.ok) ctx.log('已退出旧会话');
        else ctx.log(`退出旧会话返回 HTTP ${res.status}，继续清理本地登录态`);
      } catch (error) {
        ctx.log('退出旧会话请求异常，继续清理本地登录态:', errorMessage(error));
      }
    }
  }
  await ctx.storage.delete(SESSION_KEY);
}

function isDashboardExpiringSoon(session, nowMs = Date.now()) {
  const expiresAt = Number(session && session.expiresAt);
  return Number.isFinite(expiresAt) && expiresAt - nowMs / 1000 <= DASHBOARD_REFRESH_SKEW_SECS;
}

/** Refresh a modern Dashboard session; returns null when a full relogin is needed. */
async function tryRefreshDashboardSession(ctx, siteInfo, session) {
  const baseUrl = siteInfo.baseUrl;
  if (!session || session.mode !== 'dashboard') return null;
  if (!session.refreshCookie) {
    ctx.log('Dashboard 会话缺少刷新 Cookie，无法续期，准备重新登录');
    return null;
  }
  const headers = { ...buildSiteHeaders(baseUrl, '/console'), Cookie: session.refreshCookie, ...buildCompatUserIdHeaders(session.userId) };
  const url = joinUrl(baseUrl, DASHBOARD_REFRESH_PATH);
  ctx.log('尝试刷新 Dashboard 会话:', url);
  let res;
  try { res = await siteHttp(ctx, baseUrl).post(url, {}, { headers }); } catch (error) {
    ctx.log('刷新会话请求异常，准备重新登录:', errorMessage(error));
    return null;
  }
  if (res.status === 401 || res.status === 404 || res.status === 405) {
    ctx.log(`刷新会话不可用（HTTP ${res.status}），准备重新登录`);
    return null;
  }
  const data = parseJsonSafe(res.body);
  if (!res.ok) {
    if (res.status === 409 || res.status === 429) {
      const detail = isRecord(data)
        ? [data.code, data.message].filter((value) => typeof value === 'string' && value.trim()).join(': ')
        : '';
      throw new Error(
        `刷新登录会话失败（HTTP ${res.status}${detail ? `，${detail}` : ''}）：站点会话数可能已达上限或请求过于频繁，请稍后重试或在站点中清理其他登录会话`,
      );
    }
    throw new Error(`刷新登录会话失败（HTTP ${res.status}）`);
  }
  if (!isRecord(data)) { ctx.log('刷新会话返回了非 JSON 响应，准备重新登录'); return null; }
  const parsed = parseDashboardAuthBundle(data, Date.now());
  if (parsed.kind === 'malformed') throw new Error('刷新会话响应格式异常：新版 Dashboard 会话信息不完整');
  if (parsed.kind !== 'valid') { ctx.log('刷新会话响应不是新版 Dashboard 格式，准备重新登录'); return null; }
  const cookieUpdate = applySetCookies(session.refreshCookie || '', res);
  const bundleUser = isRecord(parsed.bundle.user) ? parsed.bundle.user : {};
  const nextSession = {
    ...session,
    mode: 'dashboard',
    accessToken: parsed.bundle.token,
    expiresAt: parsed.bundle.expiresAt,
    sessionId: parsed.bundle.sessionId,
    refreshCookie: cookieUpdate.cookie || session.refreshCookie || '',
    userId: bundleUser.id !== undefined && bundleUser.id !== null ? String(bundleUser.id) : session.userId,
    username: String(bundleUser.username || bundleUser.display_name || session.username || ''),
    updatedAt: Date.now(),
  };
  await saveSession(ctx, nextSession);
  ctx.log('Dashboard 会话已刷新');
  return nextSession;
}

async function fetchSelfProfile(ctx, session) {
  const baseUrl = normalizeBaseUrl(ctx.form.baseUrl);
  const selfUrl = joinUrl(baseUrl, String(ctx.form.selfPath || '').trim() || DEFAULT_SELF_PATH);
  const res = await siteHttp(ctx, baseUrl).get(selfUrl, { headers: buildAuthHeaders(baseUrl, session, '/console') });
  const data = parseJsonSafe(res.body);
  if (res.status === 401 || res.status === 403 || !res.ok || !isRecord(data) || data.success !== true || !isRecord(data.data)) {
    const message = isRecord(data) && data.message
      ? String(data.message)
      : looksLikeHtml(res.body) ? `站点返回网页内容（HTTP ${res.status}）` : `HTTP ${res.status}`;
    return { ok: false, status: res.status, message, session };
  }
  let nextSession = await syncResponseCookies(ctx, session, res);
  const profile = data.data;
  if (profile.id !== undefined && profile.id !== null) {
    const resolvedId = String(profile.id);
    const resolvedName = String(profile.username || profile.display_name || nextSession.username || '');
    if (nextSession.userId !== resolvedId || (resolvedName && nextSession.username !== resolvedName)) {
      nextSession = { ...nextSession, userId: resolvedId, username: resolvedName || nextSession.username, updatedAt: Date.now() };
      if (nextSession.mode !== 'token' && nextSession.authType !== 'token' && !nextSession.transient) await saveSession(ctx, nextSession);
    }
  }
  return { ok: true, user: profile, session: nextSession };
}

function readQuotaNumber(user) {
  if (!isRecord(user) || user.quota === undefined || user.quota === null) return null;
  const num = Number(user.quota);
  return Number.isFinite(num) ? num : null;
}

async function fetchProfileWithRecheck(ctx, session, beforeQuota, fallbackUser) {
  let activeSession = session;
  const profile = await fetchSelfProfile(ctx, activeSession);
  if (profile.ok) activeSession = profile.session;
  let user = profile.ok ? profile.user : fallbackUser;
  let afterQuota = readQuotaNumber(user);
  const shouldRecheck =
    beforeQuota !== null && (afterQuota === null || afterQuota === beforeQuota || (afterQuota === 0 && beforeQuota > 0));
  if (shouldRecheck) {
    await ctx.sleep(BALANCE_RECHECK_DELAY_MS);
    const retry = await fetchSelfProfile(ctx, activeSession);
    if (retry.ok) {
      activeSession = retry.session;
      const retryQuota = readQuotaNumber(retry.user);
      if (retryQuota !== null) { user = retry.user; afterQuota = retryQuota; }
    }
  }
  return { session: activeSession, user, afterQuota };
}

async function performLogoutAndLogin(ctx, siteInfo, existingSession, existingBeforeQuota) {
  const cached = existingSession !== undefined ? existingSession : await readSession(ctx, siteInfo.baseUrl);
  let beforeQuota = existingBeforeQuota !== undefined ? existingBeforeQuota : null;
  if (cached && beforeQuota === null) {
    const preCheck = await fetchSelfProfile(ctx, cached);
    if (preCheck.ok) {
      beforeQuota = readQuotaNumber(preCheck.user);
      if (beforeQuota !== null) ctx.log('重登前剩余额度:', formatQuota(beforeQuota, siteInfo.quotaPerUnit));
    }
  }
  await performLogout(ctx, cached);
  const fresh = await performLogin(ctx, siteInfo);
  const checked = await fetchProfileWithRecheck(ctx, fresh.session, beforeQuota, fresh.user);
  return { session: checked.session, user: checked.user, beforeQuota, afterQuota: checked.afterQuota, relogged: true };
}

async function ensureValidSession(ctx, siteInfo, forceRelogin) {
  const baseUrl = siteInfo.baseUrl;
  const authType = getAuthType(ctx);

  if (authType === 'token') {
    const accessToken = String(ctx.form.accessToken || '').trim();
    const userId = String(ctx.form.userId || '').trim();
    if (!accessToken) throw new Error('请先填写系统访问令牌');
    if (!userId) throw new Error('请先填写用户 ID');
    const tokenSession = { authType: 'token', mode: 'token', baseUrl, accessToken, userId, username: `ID ${userId}`, updatedAt: Date.now() };
    const check = await fetchSelfProfile(ctx, tokenSession);
    if (!check.ok) throw new Error(`访问令牌验证失败（${check.message}），请检查系统访问令牌与用户 ID 是否正确`);
    const user = check.user;
    const resolvedSession = {
      ...tokenSession,
      userId: user.id !== undefined && user.id !== null ? String(user.id) : userId,
      username: String(user.username || user.display_name || tokenSession.username),
    };
    const currentQuota = readQuotaNumber(user);
    ctx.log('访问令牌验证有效，用户 ID:', resolvedSession.userId, '用户名:', resolvedSession.username);
    return { session: resolvedSession, user, beforeQuota: currentQuota, afterQuota: currentQuota, relogged: false };
  }

  if (authType === 'cookie') {
    const rawCookie = normalizeRawCookie(ctx.form.cookie);
    if (!rawCookie || !rawCookie.includes('=')) throw new Error('请先填写有效的浏览器 Cookie');
    const configuredUserId = String(ctx.form.cookieUserId || '').trim();
    const cached = await readSession(ctx, baseUrl);
    const useCached = Boolean(cached && cached.authType === 'cookie' && cached.sourceCookie === rawCookie && cached.cookie);
    const cookieSession = {
      authType: 'cookie',
      mode: 'cookie',
      baseUrl,
      cookie: useCached ? cached.cookie : rawCookie,
      sourceCookie: rawCookie,
      userId: configuredUserId || (useCached && cached.userId ? String(cached.userId) : ''),
      username: (useCached && cached.username) || '',
      updatedAt: Date.now(),
    };
    const check = await fetchSelfProfile(ctx, cookieSession);
    if (!check.ok) throw new Error(`浏览器 Cookie 已失效或无权访问（${check.message}），请在浏览器重新登录后更新 Cookie`);
    const user = check.user;
    const resolvedSession = {
      ...check.session,
      authType: 'cookie',
      mode: 'cookie',
      sourceCookie: rawCookie,
      userId: user.id !== undefined && user.id !== null ? String(user.id) : cookieSession.userId,
      username: String(user.username || user.display_name || (user.id ? `ID ${user.id}` : '当前用户')),
      updatedAt: Date.now(),
    };
    await saveSession(ctx, resolvedSession);
    const currentQuota = readQuotaNumber(user);
    ctx.log('浏览器 Cookie 验证有效，用户 ID:', resolvedSession.userId || '未知', '用户名:', resolvedSession.username);
    return { session: resolvedSession, user, beforeQuota: currentQuota, afterQuota: currentQuota, relogged: false };
  }

  const cached = await readSession(ctx, baseUrl);
  const passwordCached =
    cached && (!cached.authType || cached.authType === 'password') &&
    ((cached.mode === 'dashboard' && cached.accessToken) || ((!cached.mode || cached.mode === 'cookie') && cached.cookie))
      ? cached
      : null;
  if (forceRelogin) return await performLogoutAndLogin(ctx, siteInfo, passwordCached, null);
  if (passwordCached) {
    let active = passwordCached;
    const dashboard = active.mode === 'dashboard' && Boolean(active.accessToken);
    if (dashboard && isDashboardExpiringSoon(active)) {
      ctx.log('Dashboard 会话临近过期，尝试刷新会话...');
      const refreshed = await tryRefreshDashboardSession(ctx, siteInfo, active);
      if (refreshed) active = refreshed;
      else return await performLogoutAndLogin(ctx, siteInfo, active, null);
    }
    let check = await fetchSelfProfile(ctx, active);
    if (!check.ok && dashboard && check.status === 401) {
      ctx.log('Dashboard 会话已失效，尝试刷新会话...');
      const refreshed = await tryRefreshDashboardSession(ctx, siteInfo, active);
      if (refreshed) {
        active = refreshed;
        check = await fetchSelfProfile(ctx, active);
      } else {
        return await performLogoutAndLogin(ctx, siteInfo, active, null);
      }
    }
    if (check.ok) {
      const currentQuota = readQuotaNumber(check.user);
      ctx.log('复用缓存会话有效，用户 ID:', check.session.userId);
      return { session: check.session, user: check.user, beforeQuota: currentQuota, afterQuota: currentQuota, relogged: false };
    }
    ctx.log('缓存会话已失效，准备重新登录:', check.message);
    return await performLogoutAndLogin(ctx, siteInfo, active, null);
  }
  return await performLogoutAndLogin(ctx, siteInfo, null, null);
}

// ---------------------------------------------------------------------------
// Failure classification and quota formatting
// ---------------------------------------------------------------------------

function isAlreadyCheckedMessage(message) {
  const normalized = String(message || '').toLowerCase();
  return ['今天已经签到', '已经签到', '已签到', 'already'].some((snippet) => normalized.includes(snippet.toLowerCase()));
}

function isAuthFailureMessage(message) {
  const raw = String(message || '');
  const normalized = raw.toLowerCase();
  const invalidAccessToken =
    normalized.includes('access token') && ['无效', '失效', '过期', 'invalid', 'expired'].some((hint) => normalized.includes(hint));
  return (
    invalidAccessToken || normalized.includes('unauthorized') || normalized.includes('unauthenticated') ||
    /\bauthentication (?:is )?(?:required|failed)\b/.test(normalized) ||
    /\b(?:please|must) authenticate\b/.test(normalized) || /\bfailed to authenticate\b/.test(normalized) ||
    normalized.includes('auth required') || normalized.includes('invalid auth') ||
    normalized.includes('not logged') || normalized.includes('login required') || raw.includes('未登录')
  );
}

function isPermissionFailureMessage(message) {
  const raw = String(message || '');
  const normalized = raw.toLowerCase();
  return (
    normalized.includes('forbidden') || normalized.includes('permission denied') ||
    normalized.includes('insufficient permission') || normalized.includes('insufficient privileges') ||
    normalized.includes('no permission') || normalized.includes('do not have permission') ||
    normalized.includes("don't have permission") || normalized.includes('auth_insufficient_privilege') ||
    raw.includes('无权限') || raw.includes('没有权限') || raw.includes('权限不足') ||
    raw.includes('权限被拒绝') || raw.includes('无权进行此操作')
  );
}

function isMethodDisabledMessage(message) {
  const raw = String(message || '');
  const normalized = raw.toLowerCase();
  return (
    normalized.includes('checkin disabled') || normalized.includes('check-in disabled') ||
    normalized.includes('checkin is disabled') || normalized.includes('check-in is disabled') ||
    normalized.includes('checkin closed') || normalized.includes('check-in closed') ||
    raw.includes('签到已关闭') || raw.includes('签到未开放') || raw.includes('暂未开放签到') ||
    raw.includes('未开启签到') || raw.includes('签到功能已停用') || raw.includes('签到功能已关闭') ||
    raw.includes('签到功能未开启')
  );
}

// Match only Turnstile / human-verification failures; a bare "cloudflare" or
// plain "验证码错误" (2FA code errors) must not trigger the captcha solver.
const TURNSTILE_ERROR_HINTS = [
  'token', 'verify', 'verification', 'invalid', 'failed', 'fail', 'required', 'missing', 'empty', 'expired',
  '校验', '验证', '为空', '失败', '无效', '过期', '缺少', '未通过',
];
const CAPTCHA_ERROR_HINTS = [
  'token', 'verify', 'verification', 'invalid', 'failed', 'fail', 'required', 'missing', 'empty', 'expired',
  '校验', '验证', '为空', '失败', '无效', '过期', '缺少', '未通过',
];

function includesAnyHint(text, hints) { return hints.some((hint) => text.includes(hint)); }

function isTurnstileMessage(message) {
  const normalized = String(message || '').toLowerCase();
  if (!normalized) return false;
  if (normalized.includes('人机验证') || normalized.includes('cf-chl')) return true;
  if (normalized.includes('turnstile') && includesAnyHint(normalized, TURNSTILE_ERROR_HINTS)) return true;
  if (normalized.includes('captcha') && includesAnyHint(normalized, CAPTCHA_ERROR_HINTS)) return true;
  return false;
}

function isRateLimitedMessage(message) {
  const raw = String(message || '');
  const normalized = raw.toLowerCase();
  return (
    normalized.includes('429') || normalized.includes('rate limit') || normalized.includes('too many requests') ||
    normalized.includes('throttle') || raw.includes('频率') || raw.includes('限流') ||
    raw.includes('请求过于频繁') || raw.includes('过于频繁')
  );
}

function extractApiMessage(data, res) {
  if (isRecord(data)) {
    if (typeof data.message === 'string' && data.message.trim()) return data.message.trim();
    if (typeof data.msg === 'string' && data.msg.trim()) return data.msg.trim();
  }
  if (res && looksLikeHtml(res.body)) return `站点返回网页内容（HTTP ${res.status}，可能被 WAF 或防火墙拦截）`;
  return res ? `HTTP ${res.status}` : '';
}

function classifyFailureStatus(message, httpStatus) {
  if (isAlreadyCheckedMessage(message)) return 'already';
  if (isMethodDisabledMessage(message)) return 'disabled';
  if (isTurnstileMessage(message)) return 'turnstile';
  if (httpStatus === 429 || isRateLimitedMessage(message)) return 'rate_limited';
  if (httpStatus === 401) return 'auth_required';
  if (isPermissionFailureMessage(message)) return 'permission_denied';
  if (isAuthFailureMessage(message)) return 'auth_required';
  if (httpStatus === 403) return 'permission_denied';
  return 'failed';
}

function classifyResponseFailure(res, data) {
  if (!isRecord(data) && looksLikeHtml(res.body)) {
    return { status: 'html', httpStatus: res.status, message: `站点返回网页内容（HTTP ${res.status}，可能被 WAF 或防火墙拦截）` };
  }
  const message = extractApiMessage(data, res);
  return { status: classifyFailureStatus(message, res.status), httpStatus: res.status, message };
}

function isTerminalFailureStatus(status) {
  return status === 'auth_required' || status === 'permission_denied' || status === 'disabled' || status === 'turnstile' || status === 'rate_limited';
}

function describeFailure(failure) {
  const rawMessage = failure && failure.message ? String(failure.message) : '';
  const message = rawMessage && rawMessage !== `HTTP ${failure.httpStatus}` ? rawMessage : '';
  switch (failure && failure.status) {
    case 'already': return message || '今日已签到';
    case 'disabled': return message || '站点已关闭签到功能';
    case 'turnstile': return `${message || '触发人机验证'}（请在站点关闭 Turnstile，或在定时任务页配置并启用「CF 自动求解」，或改用「访问令牌」/「浏览器 Cookie」认证）`;
    case 'rate_limited': return `${message || '请求过于频繁'}，请稍后重试`;
    case 'permission_denied': return message || '权限不足';
    case 'auth_required': return message || '登录态已失效';
    case 'not_found': return message || `接口不存在（HTTP ${failure.httpStatus}）`;
    default: return message || `HTTP ${failure.httpStatus || '请求失败'}`;
  }
}

function formatQuota(rawQuota, quotaPerUnit) {
  if (rawQuota === null || rawQuota === undefined) return '—';
  const num = Number(rawQuota);
  if (!Number.isFinite(num)) return '—';
  const unit = Number(quotaPerUnit) > 0 ? Number(quotaPerUnit) : DEFAULT_QUOTA_PER_UNIT;
  return `$${(num / unit).toFixed(2)}`;
}

function formatQuotaDelta(beforeQuota, afterQuota, quotaPerUnit) {
  if (beforeQuota === null || afterQuota === null) return { hasDelta: false, rawDelta: 0, increased: false, label: '', compact: '' };
  const unit = Number(quotaPerUnit) > 0 ? Number(quotaPerUnit) : DEFAULT_QUOTA_PER_UNIT;
  const rawDelta = afterQuota - beforeQuota;
  const usdDelta = rawDelta / unit;
  if (Math.abs(usdDelta) < 0.005) return { hasDelta: true, rawDelta, increased: false, label: '额度无变化', compact: '' };
  const sign = usdDelta > 0 ? '+' : '-';
  const absText = `$${Math.abs(usdDelta).toFixed(2)}`;
  return { hasDelta: true, rawDelta, increased: usdDelta > 0, label: `本次额度 ${sign}${absText}`, compact: `${sign}${absText}` };
}

function formatQuotaStatus(quotaText, deltaInfo) {
  return deltaInfo && deltaInfo.compact ? `${quotaText} (${deltaInfo.compact})` : quotaText;
}

function formatRewardCompact(reward, quotaPerUnit) {
  if (!reward || typeof reward.value !== 'number' || !Number.isFinite(reward.value) || reward.value <= 0) return '';
  if (reward.kind === 'points') return `+${Math.round(reward.value * 100) / 100} 积分`;
  const unit = Number(quotaPerUnit) > 0 ? Number(quotaPerUnit) : DEFAULT_QUOTA_PER_UNIT;
  return `+$${(reward.value / unit).toFixed(2)}`;
}

function formatAccountStatus(session) {
  const username = session && session.username ? String(session.username).trim() : '';
  const userId = session && session.userId ? String(session.userId).trim() : '';
  if (username && userId && username !== `ID ${userId}`) return `${username} · ID ${userId}`;
  if (userId) return `ID ${userId}`;
  return username || '已登录';
}

function readRewardFromPayload(payload) {
  if (!isRecord(payload)) return null;
  const fields = [['quota_awarded', 'quota'], ['quota', 'quota'], ['points_awarded', 'points']];
  for (const [field, kind] of fields) {
    if (payload[field] !== undefined && payload[field] !== null) {
      const value = Number(payload[field]);
      if (Number.isFinite(value)) return { value, kind };
    }
  }
  return null;
}

function readRecordReward(record) {
  if (!isRecord(record)) return null;
  const fields = [['quota_awarded', 'quota'], ['points_awarded', 'points']];
  for (const [field, kind] of fields) {
    if (record[field] !== undefined && record[field] !== null) {
      const value = Number(record[field]);
      if (Number.isFinite(value)) return { value, kind };
    }
  }
  return null;
}

function findTodayRecord(records) {
  if (!Array.isArray(records)) return null;
  const today = localDayKey();
  for (const record of records) {
    if (!isRecord(record) || typeof record.checkin_date !== 'string') continue;
    const dateText = record.checkin_date.trim();
    if (dateText === today || dateText.slice(0, 10) === today) return record;
  }
  return null;
}

// ---------------------------------------------------------------------------
// Check-in protocol status readers
// ---------------------------------------------------------------------------

async function readNewApiCheckinStatus(ctx, baseUrl, session, pathPart) {
  const separator = pathPart.includes('?') ? '&' : '?';
  const res = await siteHttp(ctx, baseUrl).get(joinUrl(baseUrl, `${pathPart}${separator}month=${localMonthKey()}`), {
    headers: buildAuthHeaders(baseUrl, session, '/console'),
  });
  if (res.status === 404 || res.status === 405) return { kind: 'not_found', httpStatus: res.status };
  const data = parseJsonSafe(res.body);
  if (!res.ok || !isRecord(data)) return { kind: 'error', failure: classifyResponseFailure(res, data) };
  if (data.success === false) {
    const message = extractApiMessage(data, res);
    return { kind: 'error', failure: { status: classifyFailureStatus(message, res.status), httpStatus: res.status, message } };
  }
  const nextSession = await syncResponseCookies(ctx, session, res);
  const payload = isRecord(data.data) ? data.data : {};
  const stats = isRecord(payload.stats) ? payload.stats : null;
  const checkedToday =
    stats && typeof stats.checked_in_today === 'boolean'
      ? stats.checked_in_today
      : typeof payload.checked_in_today === 'boolean' ? payload.checked_in_today : null;
  if (checkedToday !== null) {
    const todayRecord = stats ? findTodayRecord(stats.records) : null;
    return {
      kind: 'new_api',
      enabled: typeof payload.enabled === 'boolean' ? payload.enabled : null,
      checkedInToday: checkedToday,
      todayRecord,
      reward: todayRecord ? readRecordReward(todayRecord) : null,
      session: nextSession,
    };
  }
  if (typeof payload.checked_in === 'boolean' && typeof payload.enabled === 'boolean') {
    return { kind: 'wong_status', enabled: payload.enabled, checkedIn: payload.checked_in, session: nextSession };
  }
  return { kind: 'unexpected', httpStatus: res.status, session: nextSession };
}

async function readWongCheckinStatus(ctx, baseUrl, session) {
  const res = await siteHttp(ctx, baseUrl).get(joinUrl(baseUrl, DEFAULT_CHECKIN_PATH), {
    headers: buildAuthHeaders(baseUrl, session, '/console'),
  });
  if (res.status === 404 || res.status === 405) return { kind: 'not_found', httpStatus: res.status };
  const data = parseJsonSafe(res.body);
  if (!res.ok || !isRecord(data)) return { kind: 'error', failure: classifyResponseFailure(res, data) };
  const nextSession = await syncResponseCookies(ctx, session, res);
  const payload = isRecord(data.data) ? data.data : {};
  if (typeof payload.enabled === 'boolean' && typeof payload.checked_in === 'boolean') {
    if (data.success === false && payload.checked_in !== true) {
      const message = extractApiMessage(data, res);
      return { kind: 'error', failure: { status: classifyFailureStatus(message, res.status), httpStatus: res.status, message } };
    }
    return { kind: 'wong_status', enabled: payload.enabled, checkedIn: payload.checked_in, session: nextSession };
  }
  return { kind: 'unexpected', httpStatus: res.status, session: nextSession };
}

async function readVeloeraCheckinStatus(ctx, baseUrl, session, siteInfo) {
  const res = await siteHttp(ctx, baseUrl).get(joinUrl(baseUrl, VELOERA_STATUS_PATH), {
    headers: buildAuthHeaders(baseUrl, session, '/console'),
  });
  if (res.status === 404 || res.status === 405) return { kind: 'not_found', httpStatus: res.status };
  const data = parseJsonSafe(res.body);
  if (!res.ok || !isRecord(data)) return { kind: 'error', failure: classifyResponseFailure(res, data) };
  if (data.success === false) {
    const message = extractApiMessage(data, res);
    return { kind: 'error', failure: { status: classifyFailureStatus(message, res.status), httpStatus: res.status, message } };
  }
  const payload = isRecord(data.data) ? data.data : {};
  if (typeof payload.can_check_in !== 'boolean') return { kind: 'unexpected', httpStatus: res.status };
  const status = siteInfo && siteInfo.status ? siteInfo.status : null;
  const enabled = status && typeof status.check_in_enabled === 'boolean' ? status.check_in_enabled : null;
  const nextSession = await syncResponseCookies(ctx, session, res);
  return { kind: 'veloera', enabled, canCheckIn: payload.can_check_in, checkedInToday: payload.can_check_in === false, session: nextSession };
}

// ---------------------------------------------------------------------------
// PoW (Proof-of-Work) challenge support
// ---------------------------------------------------------------------------

// Match only PoW failures; the standalone word "pow" keeps unrelated messages
// such as "insufficient power" from triggering a PoW retry.
const POW_ERROR_HINTS = [
  'challenge', 'nonce', 'required', 'missing', 'invalid', 'expired', 'fail', 'verify', 'verification',
  '校验', '验证', '失败', '无效', '过期', '缺少', '必填', '错误',
];

const DEFAULT_POW_CONFIG = Object.freeze({
  method: 'GET',
  requestBody: null,
  challengeIdPath: 'data.challenge_id',
  prefixPath: 'data.prefix',
  difficultyPath: 'data.difficulty',
  nonceFormat: 'hex8',
  suffix: '',
  algorithm: 'sha256',
  submitIn: 'query',
  challengeParam: 'pow_challenge',
  nonceParam: 'pow_nonce',
  hashParam: '',
  maxAttempts: null,
  maxDifficulty: 28,
});

const POW_NONCE_FORMATS = ['hex8', 'decimal', 'hex'];
const POW_SUBMIT_LOCATIONS = ['query', 'body', 'header'];
const POW_NONCE_PATTERNS = {
  hex8: /^[0-9a-f]{8}$/,
  decimal: /^\d+$/,
  hex: /^[0-9a-f]+$/,
};

function isPowMessage(message) {
  const normalized = String(message || '').toLowerCase();
  if (!normalized) return false;
  const mentionsPow =
    /(^|[^a-z])pow([^a-z]|$)/i.test(normalized) ||
    /proof[\s_-]*of[\s_-]*work/.test(normalized) ||
    normalized.includes('工作量证明') ||
    normalized.includes('算力验证') ||
    normalized.includes('算力校验');
  if (!mentionsPow) return false;
  return includesAnyHint(normalized, POW_ERROR_HINTS);
}

function renderTemplateValue(value, vars) {
  if (typeof value === 'string') {
    return value.replace(/\{\{\s*action\s*\}\}/g, String(vars && vars.action !== undefined ? vars.action : ''));
  }
  if (Array.isArray(value)) return value.map((item) => renderTemplateValue(item, vars));
  if (isRecord(value)) {
    const rendered = {};
    for (const [key, item] of Object.entries(value)) rendered[key] = renderTemplateValue(item, vars);
    return rendered;
  }
  return value;
}

function readJsonPath(root, pathExpr) {
  const raw = String(pathExpr === undefined || pathExpr === null ? '' : pathExpr).trim();
  if (!raw || raw === '$' || raw === '$.') return root;
  const stripped = raw.startsWith('$.') ? raw.slice(2) : raw.startsWith('$') ? raw.slice(1) : raw;
  if (!stripped) return root;
  let current = root;
  for (const segment of stripped.split('.')) {
    if (!segment) continue;
    if (Array.isArray(current) && /^\d+$/.test(segment)) {
      current = current[Number(segment)];
    } else if (isRecord(current)) {
      current = current[segment];
    } else {
      return undefined;
    }
    if (current === undefined) return undefined;
  }
  return current;
}

function resolvePowConfig(ctx) {
  const form = (ctx && ctx.form) || {};
  const config = { ...DEFAULT_POW_CONFIG, challengePath: String(form.powChallengePath || '').trim() };
  const raw = String(form.powCustomConfig || '').trim();
  if (!raw) return config;
  let parsed;
  try { parsed = JSON.parse(raw); } catch (error) {
    throw new Error(`PoW 自定义协议 JSON 解析失败：${errorMessage(error)}`);
  }
  if (!isRecord(parsed)) throw new Error('PoW 自定义协议 JSON 必须是一个对象');
  const hasValue = (key) => hasOwn(parsed, key) && parsed[key] !== null && parsed[key] !== undefined;
  if (hasValue('method')) {
    if (typeof parsed.method !== 'string') throw new Error('PoW 自定义配置的 method 必须是字符串（GET 或 POST）');
    const method = parsed.method.trim().toUpperCase();
    if (method !== 'GET' && method !== 'POST') throw new Error('PoW 自定义配置的 method 仅支持 GET 或 POST');
    config.method = method;
  }
  if (hasOwn(parsed, 'requestBody') && parsed.requestBody !== undefined) {
    config.requestBody = parsed.requestBody;
  }
  if (hasValue('challengeIdPath')) {
    if (typeof parsed.challengeIdPath !== 'string') throw new Error('PoW 自定义配置的 challengeIdPath 必须是字符串');
    config.challengeIdPath = parsed.challengeIdPath.trim();
  }
  for (const key of ['prefixPath', 'difficultyPath']) {
    if (hasValue(key)) {
      if (typeof parsed[key] !== 'string' || !parsed[key].trim()) {
        throw new Error(`PoW 自定义配置的 ${key} 必须是非空字符串`);
      }
      config[key] = parsed[key].trim();
    }
  }
  if (hasValue('nonceFormat')) {
    if (typeof parsed.nonceFormat !== 'string') throw new Error('PoW 自定义配置的 nonceFormat 必须是字符串');
    const nonceFormat = parsed.nonceFormat.trim().toLowerCase();
    if (!POW_NONCE_FORMATS.includes(nonceFormat)) {
      throw new Error('PoW 自定义配置的 nonceFormat 仅支持 hex8、decimal 或 hex');
    }
    config.nonceFormat = nonceFormat;
  }
  if (hasValue('suffix')) {
    if (typeof parsed.suffix !== 'string') throw new Error('PoW 自定义配置的 suffix 必须是字符串');
    config.suffix = parsed.suffix;
  }
  if (hasValue('algorithm')) {
    if (typeof parsed.algorithm !== 'string') throw new Error('PoW 自定义配置的 algorithm 必须是字符串');
    const algorithm = parsed.algorithm.trim().toLowerCase();
    if (algorithm !== 'sha256') throw new Error('PoW 自定义配置的 algorithm 仅支持 sha256');
    config.algorithm = algorithm;
  }
  if (hasValue('submitIn')) {
    if (typeof parsed.submitIn !== 'string') throw new Error('PoW 自定义配置的 submitIn 必须是字符串');
    const submitIn = parsed.submitIn.trim().toLowerCase();
    if (!POW_SUBMIT_LOCATIONS.includes(submitIn)) {
      throw new Error('PoW 自定义配置的 submitIn 仅支持 query、body 或 header');
    }
    config.submitIn = submitIn;
  }
  for (const key of ['challengeParam', 'nonceParam', 'hashParam']) {
    if (hasValue(key)) {
      if (typeof parsed[key] !== 'string') throw new Error(`PoW 自定义配置的 ${key} 必须是字符串`);
      config[key] = parsed[key].trim();
    }
  }
  if (hasValue('maxAttempts')) {
    const maxAttempts = parsed.maxAttempts;
    if (
      typeof maxAttempts !== 'number' || !Number.isInteger(maxAttempts) ||
      maxAttempts < 0 || maxAttempts > Number.MAX_SAFE_INTEGER
    ) {
      throw new Error('PoW 自定义配置的 maxAttempts 必须是非负整数（0 表示不限次数）');
    }
    config.maxAttempts = maxAttempts;
  }
  if (hasValue('maxDifficulty')) {
    const maxDifficulty = parsed.maxDifficulty;
    if (typeof maxDifficulty !== 'number' || !Number.isInteger(maxDifficulty) || maxDifficulty < 0 || maxDifficulty > 256) {
      throw new Error('PoW 自定义配置的 maxDifficulty 必须是 0 到 256 之间的整数');
    }
    config.maxDifficulty = maxDifficulty;
  }
  return config;
}

function resolveChallengePlan(ctx, siteInfo, purpose) {
  const mode = getChallengeMode(ctx);
  if (mode === 'off') {
    return { needTurnstile: false, needPow: false, allowTurnstileRetry: false, allowPowRetry: false, strictTurnstile: false, strictPow: false };
  }
  if (mode === 'pow') {
    return { needTurnstile: false, needPow: true, allowTurnstileRetry: false, allowPowRetry: true, strictTurnstile: false, strictPow: true };
  }
  if (mode === 'turnstile') {
    return { needTurnstile: true, needPow: false, allowTurnstileRetry: true, allowPowRetry: false, strictTurnstile: true, strictPow: false };
  }
  if (mode === 'both') {
    return { needTurnstile: true, needPow: true, allowTurnstileRetry: true, allowPowRetry: true, strictTurnstile: true, strictPow: true };
  }
  const status = siteInfo && isRecord(siteInfo.status) ? siteInfo.status : null;
  const powEnabled = Boolean(status && status.pow_enabled === true);
  const powMode = String((status && status.pow_mode) || '').trim().toLowerCase();
  const statusTurnstile = Boolean(status && status.turnstile_check === true);
  let needPow = false;
  let needTurnstile = false;
  if (powEnabled) {
    if (powMode === 'replace') {
      needPow = true;
    } else if (powMode === 'fallback') {
      if (statusTurnstile && solverIsUsable(ctx, 'solveTurnstile')) {
        needTurnstile = purpose === 'login';
        needPow = false;
      } else {
        needPow = true;
      }
    } else {
      needPow = true;
      needTurnstile = purpose === 'login' ? statusTurnstile : statusTurnstile && solverIsUsable(ctx, 'solveTurnstile');
    }
  } else {
    needTurnstile = purpose === 'login' && statusTurnstile;
  }
  return {
    needTurnstile,
    needPow,
    allowTurnstileRetry: true,
    allowPowRetry: true,
    strictPow: false,
    strictTurnstile: purpose === 'login' && needTurnstile,
  };
}

function buildPowChallengeUrl(baseUrl, action, powConfig) {
  const challengePath = String((powConfig && powConfig.challengePath) || '').trim();
  if (!challengePath) {
    return withQueryParam(joinUrl(baseUrl, POW_CHALLENGE_PATH), 'action', action);
  }
  return joinUrl(baseUrl, renderTemplateValue(challengePath, { action }));
}

async function fetchPowChallenge(ctx, siteInfo, session, action, powConfig) {
  const baseUrl = siteInfo.baseUrl;
  const url = buildPowChallengeUrl(baseUrl, action, powConfig);
  const headers = session
    ? buildAuthHeaders(baseUrl, session, '/console')
    : buildSiteHeaders(baseUrl, '/login');
  let res;
  try {
    if (powConfig.method === 'POST') {
      const requestBody = renderTemplateValue(
        powConfig.requestBody === null || powConfig.requestBody === undefined ? {} : powConfig.requestBody,
        { action },
      );
      res = await siteHttp(ctx, baseUrl).post(url, requestBody, { headers });
    } else {
      res = await siteHttp(ctx, baseUrl).get(url, { headers });
    }
  } catch (error) {
    throw new Error(`获取 PoW 挑战失败：${errorMessage(error)}`);
  }
  const data = parseJsonSafe(res.body);
  const nextSession = session ? await syncResponseCookies(ctx, session, res) : session;
  const apiFailed = !res.ok || (isRecord(data) && data.success === false);
  if (res.status === 401 || (apiFailed && classifyResponseFailure(res, data).status === 'auth_required')) {
    return { ok: false, status: 'auth_required', httpStatus: res.status, message: extractApiMessage(data, res), session: nextSession };
  }
  if (res.status === 404 || res.status === 405) {
    return { ok: false, status: 'not_found', httpStatus: res.status, message: `站点未提供挑战接口（HTTP ${res.status}）`, session: nextSession };
  }
  if (!isRecord(data)) {
    throw new Error(`获取 PoW 挑战失败：响应不是有效的 JSON（HTTP ${res.status}）`);
  }
  if (!res.ok || data.success === false) {
    throw new Error(`获取 PoW 挑战失败：${extractApiMessage(data, res)}`);
  }
  let challengeId = '';
  if (powConfig.challengeIdPath) {
    const rawChallengeId = readJsonPath(data, powConfig.challengeIdPath);
    challengeId = typeof rawChallengeId === 'string'
      ? rawChallengeId.trim()
      : typeof rawChallengeId === 'number' && Number.isFinite(rawChallengeId)
        ? String(rawChallengeId)
        : '';
    if (!challengeId) throw new Error('获取 PoW 挑战失败：响应缺少有效的 challenge_id');
  }
  const rawPrefix = readJsonPath(data, powConfig.prefixPath);
  const prefix = typeof rawPrefix === 'string' ? rawPrefix : '';
  if (!prefix.trim()) throw new Error('获取 PoW 挑战失败：响应缺少有效的 prefix');
  const rawDifficulty = readJsonPath(data, powConfig.difficultyPath);
  const requiredBits = typeof rawDifficulty === 'number'
    ? rawDifficulty
    : typeof rawDifficulty === 'string' && rawDifficulty.trim() ? Number(rawDifficulty) : NaN;
  if (!Number.isFinite(requiredBits) || requiredBits < 0 || !Number.isInteger(requiredBits)) {
    throw new Error('获取 PoW 挑战失败：响应缺少有效的 difficulty');
  }
  if (requiredBits > powConfig.maxDifficulty) {
    throw new Error(`PoW 挑战难度（${requiredBits} bit）超过安全上限（${powConfig.maxDifficulty} bit），已拒绝计算`);
  }
  return { ok: true, challenge: { challengeId, prefix, difficulty: requiredBits }, session: nextSession };
}

/**
 * Delegates the nonce search to the sandbox's native `ctx.crypto.solvePow` so
 * the loop runs in Rust instead of crossing the QuickJS boundary per hash.
 */
function solvePowChallenge(ctx, prefix, difficulty, powConfig) {
  if (!ctx || !ctx.crypto || typeof ctx.crypto.solvePow !== 'function') {
    throw new Error('沙箱缺少 PoW 求解能力，无法完成 PoW 挑战计算');
  }
  const requiredBits = Math.max(0, Math.floor(Number(difficulty) || 0));
  ctx.log(`开始计算 PoW 挑战：难度 ${requiredBits} bit`);
  const solveOptions = {
    algorithm: powConfig.algorithm,
    nonceFormat: powConfig.nonceFormat,
    suffix: powConfig.suffix,
  };
  if (powConfig.maxAttempts !== null) solveOptions.maxAttempts = powConfig.maxAttempts;
  const result = ctx.crypto.solvePow(String(prefix), requiredBits, solveOptions);
  const nonce = isRecord(result) && typeof result.nonce === 'string' ? result.nonce : '';
  const attempts = isRecord(result) && result.attempts !== null && result.attempts !== undefined
    ? Number(result.attempts)
    : NaN;
  const hash = isRecord(result) && typeof result.hash === 'string' ? result.hash : '';
  const noncePattern = POW_NONCE_PATTERNS[powConfig.nonceFormat] || POW_NONCE_PATTERNS.hex8;
  if (!noncePattern.test(nonce) || !Number.isFinite(attempts) || attempts < 0 || !/^[0-9a-f]{64}$/.test(hash)) {
    throw new Error('PoW 挑战计算结果无效：沙箱未返回合法的 nonce、尝试次数或哈希');
  }
  ctx.log(`PoW 挑战计算完成：难度 ${requiredBits} bit，格式 ${powConfig.nonceFormat}，尝试 ${attempts} 次，nonce ${nonce}`);
  return { nonce, attempts, hash };
}

async function acquirePowSolution(ctx, siteInfo, session, action, powConfig) {
  const fetched = await fetchPowChallenge(ctx, siteInfo, session, action, powConfig);
  if (!fetched.ok) {
    return { status: fetched.status, httpStatus: fetched.httpStatus, message: fetched.message, session: fetched.session };
  }
  const solved = solvePowChallenge(ctx, fetched.challenge.prefix, fetched.challenge.difficulty, powConfig);
  return {
    status: 'ok',
    challengeId: fetched.challenge.challengeId,
    nonce: solved.nonce,
    hash: solved.hash,
    attempts: solved.attempts,
    difficulty: fetched.challenge.difficulty,
    session: fetched.session,
  };
}

function applyChallengeToRequest(baseUrl, baseBody, baseHeaders, turnstileToken, powSolution, powConfig) {
  let url = String(baseUrl || '');
  const body = { ...(baseBody || {}) };
  const headers = { ...(baseHeaders || {}) };
  if (turnstileToken) url = withQueryParam(url, 'turnstile', turnstileToken);
  if (powSolution) {
    const submitIn = (powConfig && powConfig.submitIn) || 'query';
    const entries = [];
    if (powSolution.challengeId && powConfig && powConfig.challengeParam) {
      entries.push([powConfig.challengeParam, powSolution.challengeId]);
    }
    if (powSolution.nonce && powConfig && powConfig.nonceParam) {
      entries.push([powConfig.nonceParam, powSolution.nonce]);
    }
    if (powSolution.hash && powConfig && powConfig.hashParam) {
      entries.push([powConfig.hashParam, powSolution.hash]);
    }
    for (const [name, value] of entries) {
      if (submitIn === 'body') body[name] = value;
      else if (submitIn === 'header') headers[name] = value;
      else url = withQueryParam(url, name, value);
    }
  }
  return { url, body, headers };
}

// ---------------------------------------------------------------------------
// Generic check-in submitter + readback confirmation
// ---------------------------------------------------------------------------

async function submitProtocolCheckin(ctx, siteInfo, session, protocol, pathPart, extraHeaders, options = {}) {
  const baseUrl = siteInfo.baseUrl;
  const baseCheckinUrl = joinUrl(baseUrl, pathPart);
  const powConfig = resolvePowConfig(ctx);
  const plan = resolveChallengePlan(ctx, siteInfo, 'checkin');
  const skipPrePow = Boolean(options && options.skipPrePow) && !plan.strictPow;
  let activeSession = session;
  let turnstileToken = '';
  let powSolution = null;

  if (plan.needTurnstile) {
    if (!solverIsUsable(ctx, 'solveTurnstile')) {
      if (plan.strictTurnstile) {
        // Raises the preview / unavailable error with recovery hints.
        await solveTurnstileFor(ctx, siteInfo, '签到');
      }
    } else {
      turnstileToken = await solveTurnstileFor(ctx, siteInfo, '签到');
    }
  }
  if (plan.needPow && !skipPrePow) {
    const acquired = await acquirePowSolution(ctx, siteInfo, activeSession, 'checkin', powConfig);
    if (acquired.status === 'auth_required') {
      return { status: 'auth_required', httpStatus: acquired.httpStatus, message: acquired.message, protocol, session: acquired.session || activeSession };
    }
    if (acquired.status === 'not_found') {
      if (plan.strictPow) throw new Error(`获取 PoW 挑战失败：${acquired.message}`);
      ctx.log('站点未提供 PoW 挑战接口，跳过 PoW 直接尝试签到:', acquired.message);
    } else {
      powSolution = acquired;
      activeSession = acquired.session || activeSession;
    }
  }
  const buildBaseHeaders = () => ({
    ...buildAuthHeaders(baseUrl, activeSession, '/console'),
    ...(extraHeaders || {}),
  });
  const baseBody = {};
  let prepared = applyChallengeToRequest(baseCheckinUrl, baseBody, buildBaseHeaders(), turnstileToken, powSolution, powConfig);
  let url = prepared.url;
  let body = prepared.body;
  let headers = prepared.headers;
  ctx.log('请求签到接口:', redactUrlForLog(url));
  let res = await siteHttp(ctx, baseUrl).post(url, body, { headers });
  if (res.status === 404 || res.status === 405) return { status: 'not_found', httpStatus: res.status, protocol };
  let data = parseJsonSafe(res.body);
  const payloadSucceeded = (response, payload) =>
    Boolean(response && response.ok) && isRecord(payload) &&
    (payload.success === true || (payload.success !== false && (payload.ret === 1 || payload.code === 0)));
  let turnstileRetried = false;
  let powRetries = 0;
  while (!payloadSucceeded(res, data)) {
    const failureMessage = extractApiMessage(data, res);
    const status = isRecord(siteInfo && siteInfo.status) ? siteInfo.status : null;
    const powMode = String((status && status.pow_mode) || '').trim().toLowerCase();
    const canRetryTurnstile = isTurnstileMessage(failureMessage) && plan.allowTurnstileRetry && !turnstileRetried;
    const solverAvailable = solverIsUsable(ctx, 'solveTurnstile');
    const retryWithPowFromTurnstile = canRetryTurnstile && !solverAvailable &&
      getChallengeMode(ctx) === 'auto' && Boolean(status && status.pow_enabled === true) &&
      powMode === 'fallback' && powRetries < 2;
    let retryLogMessage = '';
    if (canRetryTurnstile && solverAvailable) {
      turnstileRetried = true;
      turnstileToken = await solveTurnstileFor(ctx, siteInfo, '签到');
      if (powSolution || plan.needPow) {
        const refreshed = await acquirePowSolution(ctx, siteInfo, activeSession, 'checkin', powConfig);
        if (refreshed.status === 'auth_required') {
          return { status: 'auth_required', httpStatus: refreshed.httpStatus, message: refreshed.message, protocol, session: refreshed.session || activeSession };
        }
        if (refreshed.status === 'not_found') throw new Error(`获取 PoW 挑战失败：${refreshed.message}`);
        powSolution = refreshed;
        activeSession = refreshed.session || activeSession;
      }
      retryLogMessage = '签到提示 Turnstile 校验失败，重新求解后重试:';
    } else if (
      retryWithPowFromTurnstile ||
      (!canRetryTurnstile && isPowMessage(failureMessage) && plan.allowPowRetry && powRetries < 2)
    ) {
      powRetries += 1;
      if (turnstileToken) {
        if (plan.allowTurnstileRetry && solverAvailable && !turnstileRetried) {
          turnstileRetried = true;
          turnstileToken = await solveTurnstileFor(ctx, siteInfo, '签到');
        } else if (!plan.needTurnstile) {
          turnstileToken = '';
        } else {
          break;
        }
      }
      const refreshed = await acquirePowSolution(ctx, siteInfo, activeSession, 'checkin', powConfig);
      if (refreshed.status === 'auth_required') {
        return { status: 'auth_required', httpStatus: refreshed.httpStatus, message: refreshed.message, protocol, session: refreshed.session || activeSession };
      }
      if (refreshed.status === 'not_found') throw new Error(`获取 PoW 挑战失败：${refreshed.message}`);
      powSolution = refreshed;
      activeSession = refreshed.session || activeSession;
      retryLogMessage = '签到提示 PoW 校验失败，重新获取挑战并计算后重试:';
    } else {
      break;
    }
    prepared = applyChallengeToRequest(baseCheckinUrl, baseBody, buildBaseHeaders(), turnstileToken, powSolution, powConfig);
    url = prepared.url;
    body = prepared.body;
    headers = prepared.headers;
    ctx.log(retryLogMessage, redactUrlForLog(url));
    res = await siteHttp(ctx, baseUrl).post(url, body, { headers });
    if (res.status === 404 || res.status === 405) return { status: 'not_found', httpStatus: res.status, protocol };
    data = parseJsonSafe(res.body);
  }
  if (!res.ok || !isRecord(data)) return { ...classifyResponseFailure(res, data), protocol, session: activeSession };
  const nextSession = await syncResponseCookies(ctx, activeSession, res);
  const payload = isRecord(data.data) ? data.data : {};
  const rawMessage = extractApiMessage(data, res);
  const message = rawMessage && rawMessage !== 'HTTP 200' ? rawMessage : '';
  const reward = readRewardFromPayload(payload);
  if (payload.enabled === false) {
    return { status: 'disabled', message: message || '站点已关闭签到功能', protocol, session: nextSession };
  }
  // `success: false` is an explicit failure even when a legacy `ret`/`code`
  // field looks positive; only payloads without a `success` flag rely on them.
  const succeeded = data.success === true || (data.success !== false && (data.ret === 1 || data.code === 0));
  if (succeeded) {
    const already = isAlreadyCheckedMessage(message);
    return {
      status: already ? 'already' : 'checked_in',
      message: message || (already ? '今日已签到' : '签到成功'),
      reward,
      protocol,
      httpStatus: res.status,
      session: nextSession,
    };
  }
  if (isAlreadyCheckedMessage(message) || payload.checked_in === true) {
    return { status: 'already', message: message || '今日已签到', reward, protocol, httpStatus: res.status, session: nextSession };
  }
  const failure = classifyResponseFailure(res, data);
  if (failure.status === 'already') {
    return { status: 'already', message: failure.message, reward, protocol, httpStatus: res.status, session: nextSession };
  }
  return { ...failure, protocol, session: nextSession };
}

async function submitWithReadback(ctx, siteInfo, session, protocol, pathPart, extraHeaders, options = {}) {
  const result = await submitProtocolCheckin(ctx, siteInfo, session, protocol, pathPart, extraHeaders, options);
  if (result.status !== 'failed' && result.status !== 'html') return result;
  ctx.log('签到接口返回异常，回读签到状态确认是否已签到...');
  const activeSession = result.session || session;
  let readback;
  if (protocol === 'veloera') readback = await readVeloeraCheckinStatus(ctx, siteInfo.baseUrl, activeSession, siteInfo);
  else if (protocol === 'wong') readback = await readWongCheckinStatus(ctx, siteInfo.baseUrl, activeSession);
  else readback = await readNewApiCheckinStatus(ctx, siteInfo.baseUrl, activeSession, pathPart);
  const sessionAfter = (readback && readback.session) || activeSession;
  if (readback) {
    const disabled =
      protocol === 'veloera' ? readback.kind === 'veloera' && readback.enabled === false
        : protocol === 'wong' ? readback.kind === 'wong_status' && readback.enabled === false
          : readback.kind === 'new_api' && readback.enabled === false;
    if (disabled) return { status: 'disabled', message: '站点已关闭签到功能', protocol, session: sessionAfter };
    const confirmed =
      protocol === 'veloera' ? readback.kind === 'veloera' && readback.canCheckIn === false
        : protocol === 'wong' ? readback.kind === 'wong_status' && readback.checkedIn === true
          : readback.kind === 'new_api' && readback.checkedInToday === true;
    if (confirmed) {
      return {
        status: 'checked_in',
        message: '签到成功（已回读确认）',
        reward: readback.kind === 'new_api' ? readback.reward : null,
        protocol,
        readbackConfirmed: true,
        session: sessionAfter,
      };
    }
  }
  return result;
}

// ---------------------------------------------------------------------------
// Protocol flows
// ---------------------------------------------------------------------------

async function continueNewApiFlow(ctx, siteInfo, session, pathPart, read) {
  const activeSession = read.session || session;
  if (read.enabled === false) return { status: 'disabled', message: '站点已关闭签到功能', protocol: 'new_api', session: activeSession };
  if (read.checkedInToday === true) return { status: 'already', message: '今日已签到', reward: read.reward, protocol: 'new_api', session: activeSession };
  return await submitWithReadback(ctx, siteInfo, activeSession, 'new_api', pathPart);
}

async function continueWongFlow(ctx, siteInfo, session, read) {
  const activeSession = read.session || session;
  if (read.enabled === false) return { status: 'disabled', message: '站点已关闭签到功能', protocol: 'wong', session: activeSession };
  if (read.checkedIn === true) return { status: 'already', message: '今日已签到', protocol: 'wong', session: activeSession };
  return await submitWithReadback(ctx, siteInfo, activeSession, 'wong', DEFAULT_CHECKIN_PATH);
}

async function continueVeloeraFlow(ctx, siteInfo, session, read) {
  const activeSession = read.session || session;
  if (read.enabled === false) return { status: 'disabled', message: '站点已关闭签到功能', protocol: 'veloera', session: activeSession };
  if (read.canCheckIn === false) return { status: 'already', message: '今日已签到', protocol: 'veloera', session: activeSession };
  return await submitWithReadback(ctx, siteInfo, activeSession, 'veloera', VELOERA_CHECKIN_PATH);
}

async function runNewApiFlow(ctx, siteInfo, session) {
  const pathPart = resolveConfiguredCheckinPath(ctx);
  const read = await readNewApiCheckinStatus(ctx, siteInfo.baseUrl, session, pathPart);
  if (read.kind === 'new_api') return await continueNewApiFlow(ctx, siteInfo, session, pathPart, read);
  if (read.kind === 'wong_status') return await continueWongFlow(ctx, siteInfo, session, read);
  if (read.kind === 'not_found') return { status: 'no_endpoint', message: `签到接口 ${pathPart} 不存在（HTTP ${read.httpStatus}）`, protocol: 'new_api' };
  // An HTML or non-target JSON pre-read (e.g. SPA fallback) carries no status
  // signal: skip it and let the mutation attempt produce the authoritative result.
  if (read.kind === 'error' && isTerminalFailureStatus(read.failure.status)) return read.failure;
  return await submitWithReadback(ctx, siteInfo, session, 'new_api', pathPart);
}

async function runWongFlow(ctx, siteInfo, session) {
  const read = await readWongCheckinStatus(ctx, siteInfo.baseUrl, session);
  if (read.kind === 'wong_status') return await continueWongFlow(ctx, siteInfo, session, read);
  if (read.kind === 'not_found') return { status: 'no_endpoint', message: '签到接口 /api/user/checkin 不存在', protocol: 'wong' };
  if (read.kind === 'error' && isTerminalFailureStatus(read.failure.status)) return read.failure;
  return await submitWithReadback(ctx, siteInfo, session, 'wong', DEFAULT_CHECKIN_PATH);
}

async function runVeloeraFlow(ctx, siteInfo, session) {
  if (siteInfo.status && siteInfo.status.check_in_enabled === false) return { status: 'disabled', message: '站点已关闭签到功能', protocol: 'veloera' };
  const read = await readVeloeraCheckinStatus(ctx, siteInfo.baseUrl, session, siteInfo);
  if (read.kind === 'veloera') return await continueVeloeraFlow(ctx, siteInfo, session, read);
  if (read.kind === 'not_found') return { status: 'no_endpoint', message: '签到接口 /api/user/check_in_status 不存在', protocol: 'veloera' };
  if (read.kind === 'error' && isTerminalFailureStatus(read.failure.status)) return read.failure;
  return await submitWithReadback(ctx, siteInfo, session, 'veloera', VELOERA_CHECKIN_PATH);
}

async function runCustomFlow(ctx, siteInfo, session) {
  const pathPart = resolveConfiguredCheckinPath(ctx);
  const read = await readNewApiCheckinStatus(ctx, siteInfo.baseUrl, session, pathPart);
  if (read.kind === 'new_api') return await continueNewApiFlow(ctx, siteInfo, session, pathPart, read);
  if (read.kind === 'wong_status') return await continueWongFlow(ctx, siteInfo, session, read);
  if (read.kind === 'error' && isTerminalFailureStatus(read.failure.status)) return read.failure;
  return await submitWithReadback(ctx, siteInfo, session, 'custom', pathPart);
}

async function runAutoCheckinFlow(ctx, siteInfo, session) {
  const baseUrl = siteInfo.baseUrl;
  const configuredPath = resolveConfiguredCheckinPath(ctx);
  if (configuredPath !== DEFAULT_CHECKIN_PATH) return await runNewApiFlow(ctx, siteInfo, session);
  const tried = [];

  const read = await readNewApiCheckinStatus(ctx, baseUrl, session, configuredPath);
  if (read.kind === 'new_api') return await continueNewApiFlow(ctx, siteInfo, session, configuredPath, read);
  if (read.kind === 'wong_status') return await continueWongFlow(ctx, siteInfo, session, read);
  if (read.kind === 'error' && isTerminalFailureStatus(read.failure.status)) return read.failure;

  const wongRead = await readWongCheckinStatus(ctx, baseUrl, session);
  if (wongRead.kind === 'wong_status') return await continueWongFlow(ctx, siteInfo, session, wongRead);
  if (wongRead.kind === 'error' && isTerminalFailureStatus(wongRead.failure.status)) return wongRead.failure;

  const veloRead = await readVeloeraCheckinStatus(ctx, baseUrl, session, siteInfo);
  if (veloRead.kind === 'veloera') return await continueVeloeraFlow(ctx, siteInfo, session, veloRead);
  if (veloRead.kind === 'error' && isTerminalFailureStatus(veloRead.failure.status)) return veloRead.failure;

  tried.push(ANYROUTER_SIGN_IN_PATH);
  const anyResult = await submitProtocolCheckin(
    ctx, siteInfo, session, 'anyrouter', ANYROUTER_SIGN_IN_PATH,
    { 'X-Requested-With': 'XMLHttpRequest' },
    { skipPrePow: true },
  );
  if (anyResult.status !== 'not_found' && anyResult.status !== 'html') return anyResult;

  tried.push(VELOERA_CHECKIN_PATH);
  const veloResult = await submitWithReadback(
    ctx, siteInfo, session, 'veloera', VELOERA_CHECKIN_PATH,
    undefined,
    { skipPrePow: true },
  );
  if (veloResult.status !== 'not_found' && veloResult.status !== 'html') return veloResult;

  tried.push(configuredPath);
  const newApiResult = await submitWithReadback(
    ctx, siteInfo, session, 'new_api', configuredPath,
  );
  if (newApiResult.status !== 'not_found') return newApiResult;

  return { status: 'no_endpoint', tried, message: '未检测到可用的独立签到接口' };
}

async function executeCheckin(ctx, siteInfo, session) {
  switch (siteInfo.protocol) {
    case 'veloera': return await runVeloeraFlow(ctx, siteInfo, session);
    case 'wong': return await runWongFlow(ctx, siteInfo, session);
    case 'anyrouter':
      return await submitProtocolCheckin(ctx, siteInfo, session, 'anyrouter', ANYROUTER_SIGN_IN_PATH, { 'X-Requested-With': 'XMLHttpRequest' });
    case 'custom': return await runCustomFlow(ctx, siteInfo, session);
    case 'new_api': return await runNewApiFlow(ctx, siteInfo, session);
    default: return await runAutoCheckinFlow(ctx, siteInfo, session);
  }
}

async function readCheckinStatusSummary(ctx, siteInfo, session) {
  try {
    if (statusSaysCheckinDisabled(siteInfo.status)) return '未开启';
    const protocol = siteInfo.protocol;
    if (protocol === 'veloera') {
      const read = await readVeloeraCheckinStatus(ctx, siteInfo.baseUrl, session, siteInfo);
      if (read.kind !== 'veloera') return '—';
      if (read.enabled === false) return '未开启';
      return read.checkedInToday ? '今日已签' : '未签到';
    }
    if (protocol === 'wong') {
      const read = await readWongCheckinStatus(ctx, siteInfo.baseUrl, session);
      if (read.kind !== 'wong_status') return '—';
      if (read.enabled === false) return '未开启';
      return read.checkedIn ? '今日已签' : '未签到';
    }
    if (protocol === 'anyrouter') return '—';
    const pathPart = resolveConfiguredCheckinPath(ctx);
    const read = await readNewApiCheckinStatus(ctx, siteInfo.baseUrl, session, pathPart);
    if (read.kind === 'new_api') {
      if (read.enabled === false) return '未开启';
      if (!read.checkedInToday) return '未签到';
      const rewardText = formatRewardCompact(read.reward, siteInfo.quotaPerUnit);
      return rewardText ? `今日已签 ${rewardText}` : '今日已签';
    }
    if (read.kind === 'wong_status') {
      if (read.enabled === false) return '未开启';
      return read.checkedIn ? '今日已签' : '未签到';
    }
    if (protocol === 'auto') {
      const wongRead = await readWongCheckinStatus(ctx, siteInfo.baseUrl, session);
      if (wongRead.kind === 'wong_status') {
        if (wongRead.enabled === false) return '未开启';
        return wongRead.checkedIn ? '今日已签' : '未签到';
      }
      const veloRead = await readVeloeraCheckinStatus(ctx, siteInfo.baseUrl, session, siteInfo);
      if (veloRead.kind === 'veloera') {
        if (veloRead.enabled === false) return '未开启';
        return veloRead.checkedInToday ? '今日已签' : '未签到';
      }
    }
    return '—';
  } catch (error) {
    ctx.log('读取签到状态失败（忽略）:', errorMessage(error));
    return '—';
  }
}

// ---------------------------------------------------------------------------
// High-level flows
// ---------------------------------------------------------------------------

function buildReloginFlowResult(relogResult, quotaUnit, prefix) {
  const deltaInfo = formatQuotaDelta(relogResult.beforeQuota, relogResult.afterQuota, quotaUnit);
  const deltaPart = deltaInfo.label ? `（${deltaInfo.label}）` : '';
  return {
    session: relogResult.session,
    user: relogResult.user,
    deltaInfo,
    rewarded: deltaInfo.increased,
    shortTag: deltaInfo.increased ? `重登 ${deltaInfo.compact}` : '退出重登完成',
    summaryText: `${prefix}${deltaPart}`,
  };
}

async function runDailyReloginFlow(ctx, siteInfo) {
  if (getAuthType(ctx) !== 'password') {
    throw new Error('访问令牌与浏览器 Cookie 模式不支持「退出重登」，请将定时执行模式切换为「自动签到」或「仅保活」');
  }
  const relogResult = await performLogoutAndLogin(ctx, siteInfo);
  return buildReloginFlowResult(relogResult, siteInfo.quotaPerUnit, '已退出并重新登录');
}

async function runKeepaliveFlow(ctx, siteInfo, forceRelogin) {
  const quotaUnit = siteInfo.quotaPerUnit;
  const state = await ensureValidSession(ctx, siteInfo, forceRelogin);
  if (state.relogged) {
    const deltaInfo = formatQuotaDelta(state.beforeQuota, state.afterQuota, quotaUnit);
    const deltaPart = deltaInfo.label ? `（${deltaInfo.label}）` : '';
    return {
      session: state.session,
      user: state.user,
      deltaInfo,
      rewarded: deltaInfo.increased,
      shortTag: deltaInfo.increased ? `重登 ${deltaInfo.compact}` : '退出重登完成',
      summaryText: `已退出并重新登录${deltaPart}`,
    };
  }
  return {
    session: state.session,
    user: state.user,
    deltaInfo: { hasDelta: false, rawDelta: 0, increased: false, label: '', compact: '' },
    rewarded: false,
    shortTag: '保活正常',
    summaryText: '会话有效，保活成功',
  };
}

async function handleNoIndependentCheckin(ctx, siteInfo, state) {
  const { session, user, beforeQuota, relogged, authType, quotaUnit, disabled } = state;
  const reasonLabel = disabled ? '站点已关闭签到功能' : '未检测到独立签到接口';
  if (authType !== 'password') {
    if (disabled) {
      throw new Error('站点已关闭签到功能；当前认证方式无法执行退出重登，请切换为「仅保活」模式或改用账号密码模式');
    }
    throw new Error('未检测到该站点的独立签到接口；访问令牌与 Cookie 模式无法执行退出重登，请检查高级设置中的签到接口路径或切换为「仅保活」模式');
  }
  if (!relogged) {
    ctx.log(`${reasonLabel}，自动改走「退出并重新登录」以触发登录奖励`);
    const relogResult = await performLogoutAndLogin(ctx, siteInfo, session, beforeQuota);
    return buildReloginFlowResult(relogResult, quotaUnit, `${reasonLabel}，已自动退出并重新登录`);
  }
  const checked = await fetchProfileWithRecheck(ctx, session, beforeQuota, user);
  return buildReloginFlowResult(
    { session: checked.session, user: checked.user, beforeQuota, afterQuota: checked.afterQuota },
    quotaUnit,
    `${reasonLabel}，已完成退出并重新登录`,
  );
}

async function runCheckinOrReloginFlow(ctx, siteInfo, forceRelogin, prevalidatedState) {
  const quotaUnit = siteInfo.quotaPerUnit;
  const authType = getAuthType(ctx);
  const state = prevalidatedState || await ensureValidSession(ctx, siteInfo, authType === 'password' ? forceRelogin : false);
  let session = state.session;
  let user = state.user;
  let beforeQuota = state.beforeQuota;
  let relogged = state.relogged;

  if (statusSaysCheckinDisabled(siteInfo.status)) {
    return await handleNoIndependentCheckin(ctx, siteInfo, { session, user, beforeQuota, relogged, authType, quotaUnit, disabled: true });
  }

  let result = await executeCheckin(ctx, siteInfo, session);
  if (result.session) session = result.session;

  if (result.status === 'auth_required') {
    if (authType === 'token') {
      throw new Error(`该站点签到接口不支持访问令牌认证或令牌已失效（${describeFailure(result)}），请检查访问令牌或改用「浏览器 Cookie」认证`);
    }
    if (authType === 'cookie') {
      throw new Error(`浏览器 Cookie 已失效（${describeFailure(result)}），请在浏览器重新登录后更新 Cookie`);
    }
    ctx.log('签到接口提示登录态失效，准备退出并重新登录后重试');
    const refreshed = await performLogoutAndLogin(ctx, siteInfo, session, beforeQuota);
    session = refreshed.session;
    user = refreshed.user;
    beforeQuota = refreshed.beforeQuota;
    relogged = true;
    result = await executeCheckin(ctx, siteInfo, session);
    if (result.session) session = result.session;
  }

  if (result.status === 'auth_required') throw new Error(`签到失败：${describeFailure(result)}`);
  if (result.status === 'permission_denied') throw new Error(`签到失败：${describeFailure(result)}，请检查账号权限`);
  if (result.status === 'turnstile' || result.status === 'rate_limited') throw new Error(`签到失败：${describeFailure(result)}`);
  if (result.status === 'disabled' || result.status === 'no_endpoint' || result.status === 'not_found') {
    return await handleNoIndependentCheckin(ctx, siteInfo, {
      session, user, beforeQuota, relogged, authType, quotaUnit, disabled: result.status === 'disabled',
    });
  }
  if (result.status === 'failed' || result.status === 'html') throw new Error(`签到失败：${describeFailure(result)}`);

  const checked = await fetchProfileWithRecheck(ctx, session, beforeQuota, user);
  const deltaInfo = formatQuotaDelta(beforeQuota, checked.afterQuota, quotaUnit);
  const checkedIn = result.status === 'checked_in';
  const rewardText = formatRewardCompact(result.reward || null, quotaUnit);
  let shortTag;
  if (deltaInfo.increased) shortTag = checkedIn ? `签到 ${deltaInfo.compact}` : `今日已签 ${deltaInfo.compact}`;
  else if (checkedIn) shortTag = rewardText ? `已签到 ${rewardText}` : '签到成功';
  else shortTag = rewardText ? `今日已签 ${rewardText}` : '今日已签';
  const deltaPart = deltaInfo.label ? `（${deltaInfo.label}）` : '';
  return {
    session: checked.session,
    user: checked.user,
    deltaInfo,
    reward: result.reward || null,
    rewarded: checkedIn || deltaInfo.increased,
    shortTag,
    summaryText: `${result.message || (checkedIn ? '签到成功' : '今日已签到')}${deltaPart}`,
  };
}

// ---------------------------------------------------------------------------
// Notifications, preview guard and entry points
// ---------------------------------------------------------------------------

async function maybeNotify(ctx, isError, isReward, title, body) {
  const policy = String((ctx.form && ctx.form.notifyPolicy) || 'on_error').trim().toLowerCase();
  if (policy === 'off') return;
  if (policy === 'on_error' && !isError) return;
  if (policy === 'on_reward' && (isError || !isReward)) return;
  if (policy !== 'always' && policy !== 'on_error' && policy !== 'on_reward' && !isError) return;
  try { await ctx.notify.send(title, body); } catch (error) { ctx.log('通知发送跳过或失败:', errorMessage(error)); }
}

function previewPromptResult() {
  return {
    level: 'info',
    message: '预览模式：请先填写站点网址与认证信息，再点击「立即登录验证」或「查询余额与状态」测试；保存并启用定时任务后将自动执行登录保活与签到。',
    status: { account: '未配置', quota: '—', todayCheckin: '预览模式' },
  };
}

async function syncBrowserSession(ctx, siteInfo, browser) {
  const baseUrl = siteInfo.baseUrl;
  const quotaUnit = siteInfo.quotaPerUnit;
  const authType = getAuthType(ctx);
  const hint = parseBrowserUserHint(browser.localStorage);
  const patchForm = {};
  let activeSession = null;
  let user = null;
  let tokenFallback = false;

  if (authType === 'cookie') {
    patchForm.cookie = browser.cookie;
    const configuredUserId = String(ctx.form.cookieUserId || '').trim();
    const cookieSession = {
      authType: 'cookie',
      mode: 'cookie',
      baseUrl,
      cookie: browser.cookie,
      sourceCookie: browser.cookie,
      userId: configuredUserId || hint.userId || '',
      username: hint.username || '',
      userAgent: browser.userAgent || '',
      source: 'browser',
      updatedAt: Date.now(),
    };
    const profile = await fetchSelfProfile(ctx, cookieSession);
    if (!profile.ok) {
      throw new Error(`浏览器 Cookie 已失效或无权访问（${profile.message}），请确认已在内置浏览器中登录站点`);
    }
    user = profile.user;
    const resolvedUserId = user.id !== undefined && user.id !== null ? String(user.id) : cookieSession.userId;
    const resolvedUsername = String(user.username || user.display_name || cookieSession.username || (resolvedUserId ? `ID ${resolvedUserId}` : '当前用户'));
    activeSession = {
      ...profile.session,
      authType: 'cookie',
      mode: 'cookie',
      cookie: profile.session && profile.session.cookie ? profile.session.cookie : browser.cookie,
      sourceCookie: browser.cookie,
      userId: resolvedUserId,
      username: resolvedUsername,
      userAgent: browser.userAgent || '',
      source: 'browser',
      updatedAt: Date.now(),
    };
    await saveSession(ctx, activeSession);
    if (resolvedUserId) patchForm.cookieUserId = resolvedUserId;
  } else if (authType === 'password') {
    const passwordSession = {
      authType: 'password',
      mode: 'cookie',
      baseUrl,
      cookie: browser.cookie,
      userId: hint.userId || '',
      username: hint.username || '',
      userAgent: browser.userAgent || '',
      source: 'browser',
      updatedAt: Date.now(),
    };
    const profile = await fetchSelfProfile(ctx, passwordSession);
    if (!profile.ok) {
      throw new Error(`浏览器 Cookie 已失效或无权访问（${profile.message}），请确认已在内置浏览器中登录站点`);
    }
    user = profile.user;
    const resolvedUserId = user.id !== undefined && user.id !== null ? String(user.id) : passwordSession.userId;
    const resolvedUsername = String(user.username || user.display_name || passwordSession.username || (resolvedUserId ? `ID ${resolvedUserId}` : ''));
    activeSession = {
      ...profile.session,
      authType: 'password',
      mode: 'cookie',
      cookie: profile.session && profile.session.cookie ? profile.session.cookie : browser.cookie,
      userId: resolvedUserId,
      username: resolvedUsername,
      userAgent: browser.userAgent || '',
      source: 'browser',
      updatedAt: Date.now(),
    };
    await saveSession(ctx, activeSession);
  } else {
    const accessToken = String(ctx.form.accessToken || '').trim();
    const userId = String(ctx.form.userId || '').trim();
    if (!accessToken) throw new Error('请先填写系统访问令牌');
    if (!userId) throw new Error('请先填写用户 ID');
    const tokenSession = {
      authType: 'token',
      mode: 'token',
      baseUrl,
      accessToken,
      userId,
      username: `ID ${userId}`,
      userAgent: browser.userAgent || '',
      updatedAt: Date.now(),
    };
    const check = await fetchSelfProfile(ctx, tokenSession);
    if (check.ok) {
      user = check.user;
      const resolvedUserId = user.id !== undefined && user.id !== null ? String(user.id) : userId;
      activeSession = {
        ...tokenSession,
        userId: resolvedUserId,
        username: String(user.username || user.display_name || tokenSession.username),
      };
      ctx.log('访问令牌验证有效，用户 ID:', activeSession.userId, '用户名:', activeSession.username);
    } else {
      tokenFallback = true;
      ctx.log('访问令牌验证失败，回退使用内置浏览器捕获的会话:', check.message);
      const fallbackSession = {
        authType: 'cookie',
        mode: 'cookie',
        baseUrl,
        cookie: browser.cookie,
        sourceCookie: browser.cookie,
        userId: String(ctx.form.cookieUserId || '').trim() || hint.userId || '',
        username: hint.username || '',
        userAgent: browser.userAgent || '',
        source: 'browser',
        transient: true,
        updatedAt: Date.now(),
      };
      const fallback = await fetchSelfProfile(ctx, fallbackSession);
      if (!fallback.ok) {
        throw new Error(`访问令牌验证失败（${check.message}），且内置浏览器 Cookie 也无法访问站点（${fallback.message}），请检查访问令牌或重新在内置浏览器中登录`);
      }
      user = fallback.user;
      const resolvedUserId = user.id !== undefined && user.id !== null ? String(user.id) : fallbackSession.userId;
      const resolvedUsername = String(user.username || user.display_name || fallbackSession.username || (resolvedUserId ? `ID ${resolvedUserId}` : '当前用户'));
      activeSession = {
        ...fallbackSession,
        cookie: fallback.session && fallback.session.cookie ? fallback.session.cookie : browser.cookie,
        userId: resolvedUserId,
        username: resolvedUsername,
      };
    }
  }

  if (browser.captureMode === 'checkin') {
    const beforeQuota = readQuotaNumber(user);
    const flow = await runCheckinOrReloginFlow(ctx, siteInfo, false, {
      session: activeSession,
      user,
      beforeQuota,
      afterQuota: beforeQuota,
      relogged: false,
    });
    const quotaText = formatQuota(flow.user && flow.user.quota, quotaUnit);
    const result = {
      level: 'success',
      message: `已同步内置浏览器会话并完成签到：${flow.summaryText}（剩余额度 ${quotaText}）`,
      status: {
        account: formatAccountStatus(flow.session),
        quota: formatQuotaStatus(quotaText, flow.deltaInfo),
        todayCheckin: flow.shortTag,
      },
    };
    if (Object.keys(patchForm).length > 0) result.patchForm = patchForm;
    return result;
  }

  const quotaText = formatQuota(user && user.quota, quotaUnit);
  const todayCheckin = await readCheckinStatusSummary(ctx, siteInfo, activeSession);
  const fallbackNote = tokenFallback ? '（访问令牌验证未通过，已使用内置浏览器会话）' : '';
  const prefix = browser.captureMode === 'cookie_only' ? '已从内置浏览器同步登录态' : '已从内置浏览器同步会话';
  const result = {
    level: 'success',
    message: `${prefix}${fallbackNote}，用户 ${activeSession.username || '当前用户'}（ID: ${activeSession.userId || '未知'}），剩余额度 ${quotaText}`,
    status: {
      account: formatAccountStatus(activeSession),
      quota: quotaText,
      todayCheckin,
    },
  };
  if (Object.keys(patchForm).length > 0) result.patchForm = patchForm;
  return result;
}

export async function onAction(action, ctx) {
  const authType = getAuthType(ctx);

  if (action === 'clear_session') {
    await performLogout(ctx, undefined);
    await clearCfClearanceState(ctx);
    ctx.log(authType === 'password' ? '已退出并清空缓存登录态' : '已清除本地会话缓存');
    return {
      level: 'info',
      message: authType === 'password' ? '已退出并清除缓存的会话与用户 ID' : '已清除本地缓存（不会注销远端访问令牌或浏览器登录态）',
      status: { account: '未登录', quota: '—', todayCheckin: '—' },
    };
  }

  if (action === 'sync_browser_session') {
    if (isPreviewTrigger(ctx) && !hasBaseUrl(ctx)) return previewPromptResult();
    const browser = readBrowserSession(ctx);
    if (!browser) throw new Error('未在内置浏览器中检测到站点 Cookie，请先完成登录后再同步');
    const baseUrl = normalizeBaseUrl(ctx.form.baseUrl);
    if (browser.cfClearance) {
      const cfUserAgent = browser.userAgent || DEFAULT_USER_AGENT;
      await writeCfClearanceState(
        ctx,
        baseUrl,
        { cookie: `cf_clearance=${browser.cfClearance}`, userAgent: cfUserAgent },
        cfUserAgent,
      );
    }
    const siteInfo = await createSiteInfo(ctx);
    return await syncBrowserSession(ctx, siteInfo, browser);
  }

  if (isPreviewTrigger(ctx) && !hasBaseUrl(ctx)) return previewPromptResult();
  const siteInfo = await createSiteInfo(ctx);
  const quotaUnit = siteInfo.quotaPerUnit;

  if (action === 'test_login') {
    if (authType !== 'password') {
      const state = await ensureValidSession(ctx, siteInfo, false);
      const quotaText = formatQuota(state.user && state.user.quota, quotaUnit);
      const authLabel = authType === 'token' ? '访问令牌' : '浏览器 Cookie';
      return {
        level: 'success',
        message: `${authLabel}验证通过！用户 ${state.session.username || '当前用户'}（ID: ${state.session.userId || '未知'}），剩余额度 ${quotaText}`,
        status: { account: formatAccountStatus(state.session), quota: quotaText, todayCheckin: '—' },
      };
    }
    const flow = await runDailyReloginFlow(ctx, siteInfo);
    const quotaText = formatQuota(flow.user && flow.user.quota, quotaUnit);
    const deltaPart = flow.deltaInfo.label ? `，${flow.deltaInfo.label}` : '';
    return {
      level: 'success',
      message: `登录成功！用户 ${flow.session.username || '当前用户'}（ID: ${flow.session.userId || '未知'}）${deltaPart}，剩余额度 ${quotaText}`,
      status: {
        account: formatAccountStatus(flow.session),
        quota: formatQuotaStatus(quotaText, flow.deltaInfo),
        todayCheckin: flow.deltaInfo.increased ? `重登 ${flow.deltaInfo.compact}` : '登录成功',
      },
    };
  }

  if (action === 'check_status') {
    const state = await ensureValidSession(ctx, siteInfo, false);
    const quotaText = formatQuota(state.user && state.user.quota, quotaUnit);
    const usedText = formatQuota(state.user && state.user.used_quota, quotaUnit);
    const deltaInfo = state.relogged
      ? formatQuotaDelta(state.beforeQuota, state.afterQuota, quotaUnit)
      : { hasDelta: false, rawDelta: 0, increased: false, label: '', compact: '' };
    let todayCheckin = await readCheckinStatusSummary(ctx, siteInfo, state.session);
    if (state.relogged && deltaInfo.increased) todayCheckin = `重登 ${deltaInfo.compact}`;
    return {
      level: 'success',
      message: `${state.relogged ? '会话已刷新。' : ''}用户 ${state.session.username || '当前用户'}（ID: ${state.session.userId || '未知'}），剩余额度 ${quotaText}，已用 ${usedText}`,
      status: { account: formatAccountStatus(state.session), quota: formatQuotaStatus(quotaText, deltaInfo), todayCheckin },
    };
  }

  if (action === 'run_checkin') {
    const mode = String(ctx.form.mode || 'login_and_checkin');
    const forceRelogin = isSwitchOn(ctx.form.forceRelogin);
    const flow =
      mode === 'relogin_daily' ? await runDailyReloginFlow(ctx, siteInfo)
        : mode === 'login_keepalive' ? await runKeepaliveFlow(ctx, siteInfo, forceRelogin)
          : await runCheckinOrReloginFlow(ctx, siteInfo, forceRelogin);
    const quotaText = formatQuota(flow.user && flow.user.quota, quotaUnit);
    return {
      level: 'success',
      message: `${flow.summaryText}（剩余额度 ${quotaText}）`,
      status: { account: formatAccountStatus(flow.session), quota: formatQuotaStatus(quotaText, flow.deltaInfo), todayCheckin: flow.shortTag },
    };
  }

  throw new Error(`未知按钮操作：${action}`);
}

export async function onSchedule(ctx) {
  if (isPreviewTrigger(ctx) && !hasBaseUrl(ctx)) return previewPromptResult();
  const taskName = (ctx.task && ctx.task.name) || 'New API 定时任务';
  const mode = String(ctx.form.mode || 'login_and_checkin');
  const forceRelogin = isSwitchOn(ctx.form.forceRelogin);
  try {
    const siteInfo = await createSiteInfo(ctx);
    const quotaUnit = siteInfo.quotaPerUnit;
    const flow =
      mode === 'relogin_daily' ? await runDailyReloginFlow(ctx, siteInfo)
        : mode === 'login_keepalive' ? await runKeepaliveFlow(ctx, siteInfo, forceRelogin)
          : await runCheckinOrReloginFlow(ctx, siteInfo, forceRelogin);
    const quotaText = formatQuota(flow.user && flow.user.quota, quotaUnit);
    const fullMessage = `${flow.summaryText}｜用户 ${flow.session.username || '当前用户'}（ID: ${flow.session.userId || '未知'}）｜剩余额度 ${quotaText}`;
    ctx.log(fullMessage);
    await maybeNotify(ctx, false, Boolean(flow.rewarded), `${taskName} · ${flow.shortTag}`, fullMessage);
    return {
      level: 'success',
      message: fullMessage,
      status: {
        account: formatAccountStatus(flow.session),
        quota: formatQuotaStatus(quotaText, flow.deltaInfo),
        todayCheckin: flow.shortTag,
      },
    };
  } catch (error) {
    await maybeNotify(ctx, true, false, `${taskName} · 执行失败`, errorMessage(error));
    throw error;
  }
}
