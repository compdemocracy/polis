/* Words and numbers as the page writes them. Everything people or a model
   wrote goes through esc(). */
export const esc = (x) => String(x).replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");
export const num = (v) => Number(v).toLocaleString("en-US");
export const pct = (v) => (100 * v).toFixed(1) + "%";
export const plural = (n, word) => num(n) + " " + word + (n === 1 ? "" : "s");
/* Straight quotation marks and apostrophes as curly ones; no other character changes. */
export const smart = (s) =>
  String(s)
    .replace(/(^|[\s(\[“])"/g, "$1“")
    .replace(/"/g, "”")
    .replace(/(^|[\s(\[“])'/g, "$1‘")
    .replace(/'/g, "’");
export const list = (a) => (a.length < 2 ? a.join("") : a.slice(0, -1).join(", ") + " and " + a[a.length - 1]);
const SMALL = ["none", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten"];
export const spelled = (n) => SMALL[n] || num(n);
export const capital = (s) => s.charAt(0).toUpperCase() + s.slice(1);

const MONTHS = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
/* Dates and times are UTC, so that everyone reads the same ones. */
export function day(ms) {
  const d = new Date(ms);
  return `${d.getUTCDate()} ${MONTHS[d.getUTCMonth()]} ${d.getUTCFullYear()}`;
}
export function days(from, to) {
  if (from === null || to === null) return "";
  const a = day(from);
  const b = day(to);
  if (a === b) return b;
  return (a.slice(-4) === b.slice(-4) ? a.slice(0, -5) : a) + " to " + b;
}
export const at = (ms) => `${day(ms)}, ${new Date(ms).toISOString().slice(11, 16)} UTC`;

/* "claude-opus-5-5" is Opus 5.5, whoever serves it; any other model keeps the id it has. */
export function modelName(id) {
  const m = /(?:^|[./])claude-([a-z]+)-(\d+)(?:-(\d{1,2}))?(?![0-9])/.exec(id);
  return m ? `${capital(m[1])} ${m[2]}${m[3] ? "." + m[3] : ""}` : id;
}
