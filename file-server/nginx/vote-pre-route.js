// In-process pre-router for POST /api/v3/votes (always active when
// RUST_API_ROUTES selects postVotes).
//
// Conservative routing rule:
//   Forward to @polis_api_vote_write ONLY when the request satisfies the exact
//   structural, JSON/UTF-8, allowlist, external-id, and Bearer-presence
//   preconditions accepted by queue-rs/polis-api/src/post_votes.rs
//   (`request_reasoned`, `request_identity`, `Conversations::answers`, and
//   `prepare`'s Authorization presence/scheme check). Every other request —
//   unlisted, malformed, unsupported, ambiguous, or (when first contact is off)
//   tokenless — redirects to @polis_node_api BEFORE nginx connects to
//   polis-api-writers:5103.
//
// Authentication verification (JWT signature/claims), revocation checks, DB
// admission, and semantic vote/tid checks remain exclusively in Rust/Node.
//
// Uses its own single-pass strict RFC 8259 / serde_json-compatible parser
// instead of njs's JSON.parse so JS/njs parser leniencies (prototype lookups,
// UTF-8 BOM stripping, lone UTF-16 surrogates, non-finite numbers, leading
// zeros/plus/dots, excessive nesting) can never reach a failing writer.

var cachedListRaw = null;
var cachedListSet = null;

var hasOwn = Object.prototype.hasOwnProperty;

function makeSet(items) {
    var s = Object.create(null);
    for (var i = 0; i < items.length; i++) {
        s[items[i]] = true;
    }
    return s;
}

var ALLOWED_CONTENT_TYPES = makeSet([
    'application/json',
    'application/json; charset=utf-8',
    'application/json; charset=UTF-8'
]);

var BASE_KEYS = makeSet([
    'conversation_id',
    'tid',
    'vote',
    'starred',
    'high_priority',
    'lang',
    'pid',
    'agid'
]);

var EXTERNAL_ID_KEYS = makeSet([
    'xid',
    'x_name',
    'x_profile_image_url',
    'x_email'
]);

var CODE_RE = /^[A-Za-z0-9]{1,100}$/;
var MAX_JSON_DEPTH = 64;
var MAX_NUMBER_LEN = 64;
var MAX_NUMBER_EXP = 300;

function allowlist(raw) {
    if (raw === cachedListRaw && cachedListSet !== null) {
        return cachedListSet;
    }
    var set = Object.create(null);
    if (raw) {
        var parts = raw.split(',');
        for (var i = 0; i < parts.length; i++) {
            if (parts[i]) {
                set[parts[i]] = true;
            }
        }
    }
    cachedListRaw = raw;
    cachedListSet = set;
    return set;
}

// Mirrors queue-rs/polis-auth/src/participant.rs::request_xid_whitespace exactly.
function isXidBlank(s) {
    for (var i = 0; i < s.length; i++) {
        var c = s.charCodeAt(i);
        var ws = (
            (c >= 0x09 && c <= 0x0D) ||
            c === 0x20 ||
            c === 0xA0 ||
            c === 0x1680 ||
            (c >= 0x2000 && c <= 0x200A) ||
            c === 0x2028 ||
            c === 0x2029 ||
            c === 0x202F ||
            c === 0x205F ||
            c === 0x3000 ||
            c === 0xFEFF
        );
        if (!ws) {
            return false;
        }
    }
    return true;
}

function hexValue(c) {
    if (c >= 48 && c <= 57) return c - 48;       // '0'-'9'
    if (c >= 65 && c <= 70) return c - 55;       // 'A'-'F'
    if (c >= 97 && c <= 102) return c - 87;      // 'a'-'f'
    return -1;
}

// Strict single-pass RFC 8259 / serde_json-compatible top-level object parser.
// Returns a null-prototype object holding top-level values (only strings/null
// are retained for conversation_id and xid; other values are validated and
// discarded), or null on any syntax, surrogate, overflow, depth, duplicate-key,
// or disallowed top-level key failure.
function parseStrictTopObject(text, identityOn) {
    var len = text.length;
    var i = 0;

    function skipWs() {
        while (i < len) {
            var c = text.charCodeAt(i);
            if (c === 32 || c === 9 || c === 10 || c === 13) {
                i++;
            } else {
                break;
            }
        }
    }

    function readHex4() {
        if (i + 4 > len) return -1;
        var h0 = hexValue(text.charCodeAt(i));
        var h1 = hexValue(text.charCodeAt(i + 1));
        var h2 = hexValue(text.charCodeAt(i + 2));
        var h3 = hexValue(text.charCodeAt(i + 3));
        if (h0 < 0 || h1 < 0 || h2 < 0 || h3 < 0) return -1;
        i += 4;
        return (h0 << 12) | (h1 << 8) | (h2 << 4) | h3;
    }

    function parseString(keepValue) {
        if (i >= len || text.charCodeAt(i) !== 34) return null; // '"'
        i++;
        var out = keepValue ? '' : null;
        var chunkStart = i;
        while (i < len) {
            var c = text.charCodeAt(i);
            if (c === 34) { // closing '"'
                if (keepValue && i > chunkStart) {
                    out += text.slice(chunkStart, i);
                }
                i++;
                return keepValue ? out : '';
            }
            if (c < 0x20) {
                return null; // unescaped control character
            }
            if (c === 92) { // '\\'
                if (keepValue && i > chunkStart) {
                    out += text.slice(chunkStart, i);
                }
                i++;
                if (i >= len) return null;
                var esc = text.charCodeAt(i);
                i++;
                if (esc === 34) { if (keepValue) out += '"'; }
                else if (esc === 92) { if (keepValue) out += '\\'; }
                else if (esc === 47) { if (keepValue) out += '/'; }
                else if (esc === 98) { if (keepValue) out += '\b'; }
                else if (esc === 102) { if (keepValue) out += '\f'; }
                else if (esc === 110) { if (keepValue) out += '\n'; }
                else if (esc === 114) { if (keepValue) out += '\r'; }
                else if (esc === 116) { if (keepValue) out += '\t'; }
                else if (esc === 117) { // 'u'
                    var u = readHex4();
                    if (u < 0) return null;
                    if (u >= 0xDC00 && u <= 0xDFFF) {
                        return null; // lone low surrogate
                    }
                    if (u >= 0xD800 && u <= 0xDBFF) {
                        // High surrogate MUST be followed by \uXXXX low surrogate.
                        if (i + 2 > len || text.charCodeAt(i) !== 92 || text.charCodeAt(i + 1) !== 117) {
                            return null;
                        }
                        i += 2;
                        var v = readHex4();
                        if (v < 0xDC00 || v > 0xDFFF) {
                            return null;
                        }
                        if (keepValue) out += String.fromCharCode(u, v);
                    } else {
                        if (keepValue) out += String.fromCharCode(u);
                    }
                } else {
                    return null;
                }
                chunkStart = i;
                continue;
            }
            // Reject any literal lone surrogate code unit if present.
            if (c >= 0xD800 && c <= 0xDBFF) {
                if (i + 1 >= len) return null;
                var nextC = text.charCodeAt(i + 1);
                if (nextC < 0xDC00 || nextC > 0xDFFF) return null;
                i += 2;
                continue;
            }
            if (c >= 0xDC00 && c <= 0xDFFF) {
                return null;
            }
            i++;
        }
        return null;
    }

    function parseNumber() {
        var start = i;
        if (i < len && text.charCodeAt(i) === 45) { // '-'
            i++;
        }
        if (i >= len) return false;
        var c = text.charCodeAt(i);
        if (c === 48) { // '0'
            i++;
            // Leading zero followed by digit is invalid in RFC 8259 / serde_json.
            if (i < len && text.charCodeAt(i) >= 48 && text.charCodeAt(i) <= 57) {
                return false;
            }
        } else if (c >= 49 && c <= 57) { // '1'-'9'
            i++;
            while (i < len && text.charCodeAt(i) >= 48 && text.charCodeAt(i) <= 57) {
                i++;
            }
        } else {
            return false;
        }
        // Optional fraction
        if (i < len && text.charCodeAt(i) === 46) { // '.'
            i++;
            var fracStart = i;
            while (i < len && text.charCodeAt(i) >= 48 && text.charCodeAt(i) <= 57) {
                i++;
            }
            if (i === fracStart) return false; // trailing dot e.g. 1.
        }
        // Optional exponent
        var expVal = 0;
        if (i < len && (text.charCodeAt(i) === 101 || text.charCodeAt(i) === 69)) { // 'e' / 'E'
            i++;
            if (i < len && (text.charCodeAt(i) === 43 || text.charCodeAt(i) === 45)) { // '+' / '-'
                i++;
            }
            var expStart = i;
            while (i < len && text.charCodeAt(i) >= 48 && text.charCodeAt(i) <= 57) {
                if (expVal <= MAX_NUMBER_EXP) {
                    expVal = expVal * 10 + (text.charCodeAt(i) - 48);
                }
                i++;
            }
            if (i === expStart) return false;
            if (expVal > MAX_NUMBER_EXP) return false;
        }
        if (i - start > MAX_NUMBER_LEN) {
            return false;
        }
        var raw = text.slice(start, i);
        var num = Number(raw);
        return Number.isFinite(num);
    }

    function parseValue(depth) {
        if (depth > MAX_JSON_DEPTH) return false;
        skipWs();
        if (i >= len) return false;
        var c = text.charCodeAt(i);
        if (c === 34) { // string
            return parseString(false) !== null;
        }
        if (c === 123) { // '{'
            return parseNestedObject(depth + 1);
        }
        if (c === 91) { // '['
            return parseArray(depth + 1);
        }
        if (c === 116) { // true
            if (text.slice(i, i + 4) === 'true') { i += 4; return true; }
            return false;
        }
        if (c === 102) { // false
            if (text.slice(i, i + 5) === 'false') { i += 5; return true; }
            return false;
        }
        if (c === 110) { // null
            if (text.slice(i, i + 4) === 'null') { i += 4; return true; }
            return false;
        }
        return parseNumber();
    }

    function parseArray(depth) {
        if (depth > MAX_JSON_DEPTH) return false;
        i++; // '['
        skipWs();
        if (i < len && text.charCodeAt(i) === 93) { // ']'
            i++;
            return true;
        }
        while (true) {
            if (!parseValue(depth)) return false;
            skipWs();
            if (i >= len) return false;
            var c = text.charCodeAt(i);
            if (c === 93) { i++; return true; }
            if (c !== 44) return false; // ','
            i++;
        }
    }

    function parseNestedObject(depth) {
        if (depth > MAX_JSON_DEPTH) return false;
        i++; // '{'
        skipWs();
        if (i < len && text.charCodeAt(i) === 125) { // '}'
            i++;
            return true;
        }
        var seen = Object.create(null);
        while (true) {
            skipWs();
            var k = parseString(true);
            if (k === null) return false;
            if (hasOwn.call(seen, k)) return false;
            seen[k] = true;
            skipWs();
            if (i >= len || text.charCodeAt(i) !== 58) return false; // ':'
            i++;
            if (!parseValue(depth)) return false;
            skipWs();
            if (i >= len) return false;
            var c = text.charCodeAt(i);
            if (c === 125) { i++; return true; }
            if (c !== 44) return false; // ','
            i++;
        }
    }

    // Parse top-level object.
    skipWs();
    if (i >= len || text.charCodeAt(i) !== 123) return null; // '{'
    i++;
    skipWs();
    var out = Object.create(null);
    if (i < len && text.charCodeAt(i) === 125) { // '}'
        i++;
        skipWs();
        return i === len ? out : null;
    }
    var topSeen = Object.create(null);
    while (true) {
        skipWs();
        var key = parseString(true);
        if (key === null) return null;
        if (hasOwn.call(topSeen, key)) return null;
        topSeen[key] = true;
        if (!hasOwn.call(BASE_KEYS, key) && !(identityOn && hasOwn.call(EXTERNAL_ID_KEYS, key))) {
            return null;
        }
        skipWs();
        if (i >= len || text.charCodeAt(i) !== 58) return null; // ':'
        i++;
        skipWs();
        if (i >= len) return null;
        if (key === 'conversation_id' || key === 'xid') {
            var vc = text.charCodeAt(i);
            if (vc === 34) {
                var sv = parseString(true);
                if (sv === null) return null;
                out[key] = sv;
            } else if (vc === 110 && text.slice(i, i + 4) === 'null') {
                i += 4;
                out[key] = null;
            } else {
                // Non-string/non-null conversation_id or xid is always declined by Rust.
                return null;
            }
        } else {
            if (!parseValue(1)) return null;
        }
        skipWs();
        if (i >= len) return null;
        var sep = text.charCodeAt(i);
        if (sep === 125) { // '}'
            i++;
            break;
        }
        if (sep !== 44) return null; // ','
        i++;
    }
    skipWs();
    return i === len ? out : null;
}

function singleHeader(r, lowerName) {
    var raw = r.rawHeadersIn;
    var found = null;
    var count = 0;
    for (var i = 0; i < raw.length; i++) {
        if (raw[i][0].toLowerCase() === lowerName) {
            count++;
            if (count > 1) {
                return {ok: false, value: null};
            }
            found = raw[i][1];
        }
    }
    return {ok: true, value: found};
}

function shouldSendToWriter(r) {
    var listRaw = r.variables.polis_vote_conversations || '';
    if (!listRaw) {
        return false;
    }

    // Exact Content-Type match (single header only, null-prototype lookup).
    var ct = singleHeader(r, 'content-type');
    if (!ct.ok || ct.value === null || !hasOwn.call(ALLOWED_CONTENT_TYPES, ct.value)) {
        return false;
    }

    // Raw body must be 1..9999 bytes of valid UTF-8 with NO UTF-8 BOM.
    var buf = r.requestBuffer;
    if (!buf || buf.length < 1 || buf.length > 9999) {
        return false;
    }
    if (buf.length >= 3 && buf[0] === 0xEF && buf[1] === 0xBB && buf[2] === 0xBF) {
        return false;
    }
    var text;
    try {
        text = new TextDecoder('utf-8', {fatal: true, ignoreBOM: true}).decode(buf);
    } catch (e) {
        return false;
    }

    var identityOn = r.variables.polis_vote_identity_no_write === '1';
    var obj = parseStrictTopObject(text, identityOn);
    if (obj === null) {
        return false;
    }

    // Exact canonical conversation_id match (contract::string(v, 100) trims ASCII spaces).
    if (!hasOwn.call(obj, 'conversation_id') || typeof obj.conversation_id !== 'string') {
        return false;
    }
    var rawCid = obj.conversation_id;
    if (rawCid.length > 100) {
        return false;
    }
    var cid = rawCid.replace(/^ +| +$/g, '');
    if (!CODE_RE.test(cid)) {
        return false;
    }
    if (!hasOwn.call(allowlist(listRaw), cid)) {
        return false;
    }

    // Optional external id validation when identity_no_write is enabled.
    var hasNamedXid = false;
    if (identityOn && hasOwn.call(obj, 'xid') && obj.xid !== null) {
        var xid = obj.xid;
        if (typeof xid !== 'string' || xid.length > 999 || isXidBlank(xid)) {
            return false;
        }
        hasNamedXid = true;
    }

    // Credential policy (post_votes.rs::prepare L1710-1718 +
    // polis-auth participant::verify_claims L323-325).
    // Cookies never authenticate on the Rust writer path.
    var authHdr = singleHeader(r, 'authorization');
    if (!authHdr.ok) {
        return false;
    }
    var auth = authHdr.value;
    if (auth !== null) {
        // Any present Authorization header must carry a valid Bearer prefix & length
        // under both first_contact=0 and first_contact=1.
        return auth.length > 7 && auth.length <= 16391 && auth.slice(0, 7) === 'Bearer ';
    }
    var firstContactOn = r.variables.polis_vote_first_contact === '1';
    return firstContactOn && !hasNamedXid;
}

function route(r) {
    try {
        if (shouldSendToWriter(r)) {
            r.internalRedirect('@polis_api_vote_write');
            return;
        }
    } catch (e) {
        // Fail closed to Node before contacting polis-api-writers.
    }
    r.internalRedirect('@polis_node_api');
}

export default {route};
