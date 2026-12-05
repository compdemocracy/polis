import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { address, answer, readBlocs, TEXT } from "../src/blocs-load.js";
import { page, selectedSet, people, map, statementMap, setRows } from "../src/blocs.js";
import { denseFixture } from "./blocs-dense.fixture.mjs";
const fixture = () => JSON.parse(readFileSync(new URL("./blocs.fixture.json", import.meta.url)));
test("direct address and dated capture, one credential-free local request", async () => {
  const version = 'a'.repeat(64), calls = [];
  const location = address('/blocs_preview/r2fixture', `?version=${version}`);
  assert.equal(location.reportId,'r2fixture');
  const state = await readBlocs(async (url, options) => { calls.push([url,options]);return {status:200,json:async()=>fixture()}; },location);
  assert.equal(state.doc.schema,'polis-blocs/1');assert.equal(calls.length,1);
  assert.equal(calls[0][1].credentials,'omit');assert.equal(calls[0][0],`/api/v3/delphi/blocs?report_id=r2fixture&version=${version}`);
  assert.equal(address('/blocs_preview/<script>').reportId,null);
  const invalid=await readBlocs(()=>{throw new Error('must not substitute latest');},address('/blocs_preview/r2fixture','?version=bad'));
  assert.equal(invalid.text,TEXT.version);
  assert.equal(address('/blocs_preview/r2fixture',`?version=${version}&version=${version}`).invalidVersion,true);
});
test("busy retries are bounded; empty, missing, version, too large and failure differ", async () => {
  let calls=0,waits=0;
  const result=await readBlocs(async()=>{calls++;return {status:503,json:async()=>({})};},{reportId:'r2fixture'},async()=>{waits++;});
  assert.equal(result.text,TEXT.busy);assert.equal(calls,3);assert.equal(waits,2);
  assert.equal(answer(200,{reason:'not_stored'}).text,TEXT.none);
  assert.equal(answer(404,{message:'Could not find conversation for report_id'}).text,TEXT.missing);
  assert.equal(answer(404,{message:'polis_err_blocs_version_not_found'}).text,TEXT.version);
  assert.equal(answer(422,{}).text,TEXT.large);assert.equal(answer(500,{}).text,TEXT.failed);
});
test("drawn counts, orientation, pass and missing, no individual identifiers", () => {
  const d=fixture(), html=page(d);
  assert.match(html,/4 of 300 eligible people drawn/);assert.match(html,/320 people in the conversation/);
  assert.match(html,/For this bloc: disagree/);assert.match(html,/class="pass"/);assert.match(html,/class="missing"/);
  assert.match(html,/150 consistently for/);assert.match(html,/at least two agree\/disagree votes/);
  assert.doesNotMatch(html,/participant_id|data-person|person-id|embedding|model_name/i);
  assert.deepEqual(people(d,0).map((p)=>p.index),[0,1,3,2]);
});
test("text is escaped and empty, withheld, unknown, stale, and undrawable states are explicit", () => {
  const d=fixture();d.sets[0].heading='<script>alert(1)</script>';d.statements[0].text='<img onerror=alert(1)>';
  let html=page(d);assert.doesNotMatch(html,/<script>|<img/);assert.match(html,/&lt;script&gt;/);
  d.sets=[];d.drawing=[];d.introductory_statements=[null,null];d.evidence='insufficient_evidence';
  html=page(d);assert.match(html,/not enough evidence/);assert.match(html,/No drawable map/);assert.match(html,/Freshness unknown/);
  d.withheld_sets=1;assert.match(page(d),/1 sets withheld/);
  d.freshness={status:'stale',captured_at_ms:1000,new_votes:2,new_comments:1};assert.match(page(d),/2 new votes/);
  d.withheld_sets=0;d.evidence='measured_zero';assert.match(page(d),/No set passed/);
});
test("zero, one and many groups render, and the sheet keeps readable phone text", () => {
  for (const n of [0,1,2]) {const d=fixture();d.groups=d.groups.slice(0,n);assert.ok(page(d));}
  const css=readFileSync(new URL('../src/blocs.css',import.meta.url),'utf8');
  for (const [,size] of css.matchAll(/font-size:\s*([0-9.]+)px/g)) assert.ok(+size>=13);
  assert.match(css,/@media \(max-width: 700px\)/);assert.match(css,/:focus-visible/);assert.doesNotMatch(css,/beige/i);
  assert.match(selectedSet(fixture(),0),/aria-label="Aligned votes/);
});

test("people maps retain captured membership and distinguish the unselected, selected and statement views", () => {
  const d = fixture();
  const neutral = map(d), selected = map(d, 0), votes = statementMap(d, d.statements[0]);
  for (const html of [neutral, selected, votes]) {
    assert.equal((html.match(/class="group-outline"/g) || []).length, 2);
    assert.match(html, /class="group-label"[^>]*>A<\/text>/);
    assert.match(html, /class="group-label"[^>]*>B<\/text>/);
  }
  assert.match(neutral, /all in grey/);
  assert.doesNotMatch(neutral, /class="consistent_for"/);
  assert.match(selected, /selected bloc: green consistently for/);
  assert.match(votes, /People voting on/);
  assert.equal((votes.match(/class="agree"/g) || []).length, 2);
  assert.equal((votes.match(/class="disagree"/g) || []).length, 1);
  assert.equal((votes.match(/class="pass"/g) || []).length, 1);
  assert.match(statementMap(d, d.statements[1]), /<path class="missing"/);
  // All views preserve the same projection and group boundaries.
  const outlines = (html) => [...html.matchAll(/<polygon[^>]*>/g)].map(([tag]) => tag);
  const positions = (html) => [...html.matchAll(/cx="[^"]+" cy="[^"]+"/g)].map(([xy]) => xy);
  assert.deepEqual(outlines(neutral), outlines(selected));
  assert.deepEqual(outlines(neutral), outlines(votes));
  assert.deepEqual(positions(neutral), positions(votes));
  d.drawing[0].group = 1;
  assert.notDeepEqual(outlines(map(d)), outlines(neutral));
});

test("map context handles empty, singleton, collinear and ungrouped samples and escapes group labels", () => {
  const d = fixture();
  d.groups[0].label = '<img onerror=alert(1)>';
  d.drawing[0].position = [0, 0]; d.drawing[1].position = [0, 0];
  d.drawing[2].group = null; d.drawing[3].position = null;
  const html = map(d);
  assert.equal((html.match(/class="group-outline"/g) || []).length, 1);
  assert.equal((html.match(/<circle/g) || []).length, 3);
  assert.match(html, /&lt;img onerror=alert\(1\)&gt;/);
  assert.doesNotMatch(html, /<img|NaN|Infinity/);
  d.drawing = [d.drawing[0]];
  assert.match(map(d), /class="group-outline"/);
  d.drawing = [];
  assert.match(map(d), /No drawable map/);
  d.drawing_statements = [];
  assert.match(statementMap(d, d.statements[0]), /not drawn/);
});

test("dense sample keeps every named vote in the same ordered column across statements", () => {
  const d = denseFixture(fixture()), ordered = people(d, 0);
  assert.equal(d.drawing.length, 1600);
  const html = setRows(d, d.sets[0], 0);
  assert.match(html, /tabindex="0" role="region"/);
  assert.match(html, /Scroll sideways/);
  const strips = [...html.matchAll(/<div class="strip"[^>]*>(.*?)<\/div>/g)];
  assert.equal(strips.length, 6);
  for (const [row, id] of d.sets[0].core.entries()) {
    const column = d.drawing_statements.indexOf(id);
    for (const [g, group] of d.groups.entries()) {
      const expected = ordered.filter((p) => p.group === group.id).map((p) => p.votes[column] ?? 'missing');
      const actual = [...strips[row * 2 + g][1].matchAll(/class="([^"]+)"/g)].map(([, name]) => name);
      assert.deepEqual(actual, expected);
    }
  }
  for (const s of d.statements) assert.equal(Object.values(s.counts).reduce((a,b) => a+b, 0), d.counts.analysis_people);
});
