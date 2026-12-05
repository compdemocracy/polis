import { getJson } from "./load.js";
export const TEXT = {
  none: "No blocs analysis is stored for this conversation yet.",
  missing: "There is no report at this address.",
  version: "This saved capture is not available.",
  busy: "The blocs preview is busy. Reload the page in a moment.",
  large: "This blocs analysis is too large to send.",
  failed: "The stored blocs analysis could not be read.",
};
export function address(path, search = "") {
  const match = /^\/blocs_preview\/(r?[0-9][0-9A-Za-z]+)\/?$/.exec(path);
  const versions = new URLSearchParams(search).getAll("version");
  const version = versions[0] ?? null;
  const valid = /^[a-f0-9]{64}$/.test(version || "");
  return { reportId: match?.[1] || null, version: valid ? version : null, invalidVersion: versions.length > 1 || (versions.length === 1 && !valid) };
}
export function answer(status, body) {
  if (status === 200 && body?.schema === "polis-blocs/1") return { doc: body };
  if (status === 200 && body?.reason === "not_stored") return { text: TEXT.none };
  if (status === 404) return { text: body?.message === "polis_err_blocs_version_not_found" ? TEXT.version : body?.message === "Could not find conversation for report_id" ? TEXT.missing : TEXT.none };
  return { text: status === 503 ? TEXT.busy : status === 422 ? TEXT.large : TEXT.failed };
}
export async function readBlocs(fetchFn, location, wait = (ms) => new Promise((done) => setTimeout(done, ms))) {
  if (!location.reportId) return { text: TEXT.missing };
  if (location.invalidVersion) return { text: TEXT.version };
  const params = new URLSearchParams({ report_id: location.reportId });
  if (location.version) params.set("version", location.version);
  const url = `/api/v3/delphi/blocs?${params}`;
  let result = await getJson(fetchFn, url);
  for (const ms of [1000, 3000]) {
    if (result?.status !== 503) break;
    await wait(ms * (1 + Math.random())); result = await getJson(fetchFn, url);
  }
  return result ? answer(result.status, result.body) : { text: TEXT.failed };
}
