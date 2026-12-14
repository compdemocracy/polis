// In-process pre-router for POST /api/v3/votes (rendered only when
// RUST_API_ROUTES selects postVotes with POLIS_API_POST_VOTES_CONVERSATIONS).
//
// Sends definitively unlisted, malformed, unsupported, and (when first contact
// is off) tokenless vote POSTs directly to @polis_node_api BEFORE nginx ever
// opens a connection to polis-api-writers:5103. Only eligible listed requests
// reach @polis_api_vote_write, whose strict no-replay rule stays unchanged.
//
// Every shape and credential rule mirrors queue-rs/polis-api/src/post_votes.rs,
// queue-rs/polis-contracts/src/post_votes.rs, and
// queue-rs/polis-auth/src/participant.rs. Any uncertainty or error fails closed
// to @polis_node_api.

var cachedListRaw = null;
var cachedListSet = null;

var ALLOWED_CONTENT_TYPES = {
    'application/json': true,
    'application/json; charset=utf-8': true,
    'application/json; charset=UTF-8': true
};

var BASE_KEYS = {
    conversation_id: true,
    tid: true,
    vote: true,
    starred: true,
    high_priority: true,
    lang: true,
    pid: true,
    agid: true
};

var EXTERNAL_ID_KEYS = {
    xid: true,
    x_name: true,
    x_profile_image_url: true,
    x_email: true
};

var CODE_RE = /^[A-Za-z0-9]{1,100}$/;
var XID_BLANK_RE = /^[\t\n\v\f\r \u00a0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000\ufeff]*$/;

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

// Linear O(n) strict top-level JSON object key scanner (n <= 9999).
// Rejects any duplicate top-level key (including \uXXXX-escaped duplicates)
// so parser differences on duplicate keys can never reach polis-api-writers.
function hasDuplicateTopLevelKey(text) {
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
    function scanString() {
        var start = i;
        i++; // opening quote
        while (i < len) {
            var c = text.charCodeAt(i);
            if (c === 92) { // backslash
                i += 2;
                continue;
            }
            if (c === 34) { // closing quote
                i++;
                return text.slice(start, i);
            }
            i++;
        }
        return null;
    }
    skipWs();
    if (i >= len || text.charCodeAt(i) !== 123) { // '{'
        return true;
    }
    i++;
    skipWs();
    if (i < len && text.charCodeAt(i) === 125) { // '}'
        return false;
    }
    var seen = Object.create(null);
    var depth = 1;
    var expectKey = true;
    while (i < len && depth > 0) {
        skipWs();
        if (i >= len) {
            return true;
        }
        var c = text.charCodeAt(i);
        if (depth === 1 && expectKey) {
            if (c !== 34) {
                return true;
            }
            var rawKey = scanString();
            if (rawKey === null) {
                return true;
            }
            var decodedKey = JSON.parse(rawKey);
            if (seen[decodedKey]) {
                return true;
            }
            seen[decodedKey] = true;
            expectKey = false;
            skipWs();
            if (i >= len || text.charCodeAt(i) !== 58) { // ':'
                return true;
            }
            i++;
            continue;
        }
        if (c === 34) {
            if (scanString() === null) {
                return true;
            }
        } else if (c === 123 || c === 91) { // '{' or '['
            depth++;
            i++;
        } else if (c === 125 || c === 93) { // '}' or ']'
            depth--;
            i++;
        } else if (c === 44 && depth === 1) { // ',' at top-level object
            expectKey = true;
            i++;
        } else {
            i++;
        }
    }
    return depth !== 0;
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

    // Exact Content-Type match (single header only).
    var ct = singleHeader(r, 'content-type');
    if (!ct.ok || ct.value === null || !ALLOWED_CONTENT_TYPES[ct.value]) {
        return false;
    }

    // Raw body must be 1..9999 bytes of valid UTF-8.
    var buf = r.requestBuffer;
    if (!buf || buf.length < 1 || buf.length > 9999) {
        return false;
    }
    var text;
    try {
        text = new TextDecoder('utf-8', {fatal: true}).decode(buf);
    } catch (e) {
        return false;
    }

    // Parse JSON object and reject duplicate top-level keys.
    var obj;
    try {
        obj = JSON.parse(text);
    } catch (e) {
        return false;
    }
    if (typeof obj !== 'object' || obj === null || Array.isArray(obj)) {
        return false;
    }
    if (hasDuplicateTopLevelKey(text)) {
        return false;
    }

    // Allowed body keys (post_votes.rs request_reasoned & request_identity).
    var identityOn = r.variables.polis_vote_identity_no_write === '1';
    var keys = Object.keys(obj);
    for (var i = 0; i < keys.length; i++) {
        var k = keys[i];
        if (!BASE_KEYS[k] && !(identityOn && EXTERNAL_ID_KEYS[k])) {
            return false;
        }
    }

    // Exact canonical conversation_id match (contract::string(v, 100) trims ASCII spaces).
    if (!Object.prototype.hasOwnProperty.call(obj, 'conversation_id')) {
        return false;
    }
    var rawCid = obj.conversation_id;
    if (typeof rawCid !== 'string' || rawCid.length > 100) {
        return false;
    }
    var cid = rawCid.replace(/^ +| +$/g, '');
    if (!CODE_RE.test(cid)) {
        return false;
    }
    if (!allowlist(listRaw)[cid]) {
        return false;
    }

    // Optional external id validation when identity_no_write is enabled.
    var hasNamedXid = false;
    if (identityOn && Object.prototype.hasOwnProperty.call(obj, 'xid') && obj.xid !== null) {
        var xid = obj.xid;
        if (typeof xid !== 'string' || xid.length > 999 || XID_BLANK_RE.test(xid)) {
            return false;
        }
        hasNamedXid = true;
    }

    // Credential policy (post_votes.rs prepare & polis-auth participant::verify_claims).
    // Cookies never authenticate on the Rust writer path.
    var authHdr = singleHeader(r, 'authorization');
    if (!authHdr.ok) {
        return false;
    }
    var auth = authHdr.value;
    var hasBearer = (
        auth !== null &&
        auth.length > 7 &&
        auth.length <= 16391 &&
        auth.slice(0, 7) === 'Bearer '
    );
    var firstContactOn = r.variables.polis_vote_first_contact === '1';
    if (!firstContactOn) {
        return hasBearer;
    }
    // With first_contact=1, anonymous tokenless callers (no named xid) are
    // eligible; tokenless callers naming an xid never write in Rust.
    if (!hasBearer && hasNamedXid) {
        return false;
    }
    return true;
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
