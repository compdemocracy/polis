import { address, readBlocs, TEXT } from "./blocs-load.js";
import { page, selectedSet } from "./blocs.js";
const root = document.getElementById("report");
document.title = "Blocs preview · Polis";
function message(text) {
  root.innerHTML = '<main class="blocs"><p role="status"></p></main>';
  root.querySelector("p").textContent = text;
}
message("Loading the blocs preview…");
const locationInfo = address(location.pathname, location.search);
readBlocs(window.fetch.bind(window), locationInfo).then((state) => {
  if (!state.doc) return message(state.text);
  try {
    root.innerHTML = page(state.doc);
    document.getElementById("bloc-choice")?.addEventListener("change", (event) => {
      document.getElementById("selected-set").innerHTML = selectedSet(state.doc, Number(event.target.value));
    });
    document.getElementById("capture-version")?.addEventListener("change", (event) => {
      const next = new URL(location.href); next.search = new URLSearchParams({ version: event.target.value }); location.assign(next);
    });
  } catch { message(TEXT.failed); }
}).catch(() => message(TEXT.failed));
