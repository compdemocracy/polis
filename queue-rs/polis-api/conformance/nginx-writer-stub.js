// Test upstream for nginx-routing.sh. Each writer accepts only its own
// envelope and the generation returned by its classifier.
import crypto from 'crypto';

const STUB_GEN = '0'.repeat(64);

function reply(r) {
    let stub = r.headersIn['X-Stub'] || '';
    const comment = r.uri === '/_polis/v1/comments/classify' || r.uri === '/api/v3/comments';
    const resource = comment ? 'comments' : 'votes';
    const prefix = comment ? 'X-Polis-Comment-' : 'X-Polis-Vote-';
    const classify = r.uri === '/_polis/v1/' + resource + '/classify';
    const write = r.uri === '/api/v3/' + resource && r.method === 'POST';
    if (classify || write) {
        const type = comment ? 'application/vnd.polis.comment-envelope+http' : 'application/vnd.polis.vote-envelope+http';
        if (r.method !== 'POST' || (write && r.headersIn['Content-Type'] !== type)) {
            return r.return(400);
        }
        const bytes = r.requestBuffer;
        const head = r.requestText.split('\r\n\r\n', 1)[0];
        const line = /^[0-9a-f]{96}POST \/api\/v3\/(votes|comments) HTTP\/1\.0\r\n/.exec(head);
        if (!line || line[1] !== resource) {
            return r.return(400);
        }
        const match = /\r\nX-Stub: ([^\r\n]+)/i.exec(head);
        stub = match ? match[1] : '';
        if (classify) {
            if (stub === 'decline') return r.return(204);
            if (stub === 'classify-502') return r.return(502, 'old-binary');
            const hash = crypto.createHash('sha256').update(bytes);
            if (stub === 'revoked' || stub === 'classify-damaged-401') {
                r.headersOut['Content-Type'] = 'application/json; charset=utf-8';
                r.headersOut[prefix + 'Classify'] = 'refuse-v1 ' + hash.digest('hex');
                const body401 = stub === 'classify-damaged-401'
                    ? 'not-json-damaged'
                    : '{"error":"polis_err_treevite_session_revoked","message":"polis_err_treevite_session_revoked","status":401}';
                return r.return(401, body401);
            }
            if (stub === 'classify-bad-401') {
                r.headersOut[prefix + 'Classify'] = 'refuse-v1 ' + '0'.repeat(64);
                return r.return(401, '{"error":"polis_err_treevite_session_revoked","message":"polis_err_treevite_session_revoked","status":401}');
            }
            if (stub === 'classify-bad-yes') {
                r.headersOut[prefix + 'Writer-Gen'] = STUB_GEN;
                return r.return(200, 'yes-v1 ' + '0'.repeat(64));
            }
            r.headersOut[prefix + 'Writer-Gen'] = STUB_GEN;
            if (comment) hash.update(STUB_GEN);
            const yes = 'yes-v1 ' + hash.digest('hex');
            if (stub === 'classify-slow') {
                r.error('stub-classify-slow-seen');
                setTimeout(() => r.return(200, yes), 250);
                return;
            }
            return r.return(200, yes);
        }
        if (r.headersIn[prefix + 'Writer-Gen'] !== STUB_GEN) {
            r.headersOut[prefix + 'Dispatch'] = 'not-started';
            return r.return(502, 'gen-mismatch');
        }
        if (stub === 'stall') {
            setTimeout(() => r.return(200, 'late'), 15000);
            return;
        }
        if (stub === 'comment-marked-504') {
            r.error('stub-comment-marked-504-received');
            r.headersOut[prefix + 'Dispatch'] = 'not-started';
            return r.return(504, 'late');
        }
    }
    if (stub === 'closed') return r.return(444);
    if (stub === 'marked') r.headersOut['X-Polis-Vote-Dispatch'] = 'not-started';
    if (stub === 'comment-marked') r.headersOut['X-Polis-Comment-Dispatch'] = 'not-started';
    if (stub === 'comment-refused') r.headersOut['X-Polis-Comment-Dispatch'] = 'refused';
    const status = {marked: 502, unmarked: 502, 'comment-marked': 502, 'comment-refused': 502,
                    '202': 202, '403': 403, '500': 500}[stub] || 200;
    r.return(status, stub || 'writer');
}

export default {reply};
