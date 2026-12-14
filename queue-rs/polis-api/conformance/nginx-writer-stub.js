// Test upstream for nginx-routing.sh. Vote classify uses /_polis/v1/votes/classify
// and vote write uses POST /api/v3/votes carrying the envelope Content-Type and
// writer generation header. The same stub answers comment POSTs and read requests.
import crypto from 'crypto';

const ENVELOPE_TYPE = 'application/vnd.polis.vote-envelope+http';
const STUB_GEN = '0'.repeat(64);

function reply(r) {
    let stub = r.headersIn['X-Stub'] || '';
    const isVoteEnvelope = r.method === 'POST' && r.uri === '/api/v3/votes' &&
        r.headersIn['Content-Type'] === ENVELOPE_TYPE;
    if (r.uri === '/_polis/v1/votes/classify' || isVoteEnvelope) {
        const bytes = r.requestBuffer;
        const head = r.requestText.split('\r\n\r\n', 1)[0];
        if (!/^[0-9a-f]{96}POST \/api\/v3\/votes HTTP\/1\.0\r\n/.test(head)) {
            return r.return(400);
        }
        const match = /\r\nX-Stub: ([^\r\n]+)/i.exec(head);
        stub = match ? match[1] : '';
        if (r.uri === '/_polis/v1/votes/classify') {
            if (stub === 'decline') return r.return(204);
            const digest = crypto.createHash('sha256').update(bytes).digest('hex');
            if (stub === 'revoked') {
                r.headersOut['Content-Type'] = 'application/json; charset=utf-8';
                r.headersOut['X-Polis-Vote-Classify'] = 'refuse-v1 ' + digest;
                return r.return(401, '{"error":"polis_err_treevite_session_revoked","message":"polis_err_treevite_session_revoked","status":401}');
            }
            r.headersOut['X-Polis-Vote-Writer-Gen'] = STUB_GEN;
            return r.return(200, 'yes-v1 ' + digest);
        }
        if (r.headersIn['X-Polis-Vote-Writer-Gen'] !== STUB_GEN) {
            r.headersOut['X-Polis-Vote-Dispatch'] = 'not-started';
            return r.return(502, 'gen-mismatch');
        }
        if (stub === 'stall') {
            setTimeout(() => r.return(200, 'late'), 15000);
            return;
        }
    } else if (r.method === 'POST' && r.uri === '/api/v3/votes') {
        return r.return(400);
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
