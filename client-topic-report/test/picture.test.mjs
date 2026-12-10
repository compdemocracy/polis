import { test } from "node:test";
import assert from "node:assert/strict";
import { bars, picture, pictureButton } from "../src/marks.js";
import { readDocument } from "../src/report.js";
import { fixture } from "./fixtures.mjs";

function commentWithVotes(groups) {
  const doc = fixture("three-groups.report");
  const comment = doc.comments[0];
  comment.groups = groups.map(([agree, disagree, pass]) => ({ agree, disagree, pass }));
  for (const side of ["agree", "disagree", "pass"]) {
    comment.votes[side] = comment.groups.reduce((sum, group) => sum + group[side], 0);
  }
  const report = readDocument(doc);
  return [report, report.byId.get(comment.id)];
}

// Read the horizontal extent of each rectangle, including any with zero width.
function rectangles(html, cls) {
  const rect = /<rect class="([^"]+)" x="([^"]+)" y="[^"]+" width="([^"]+)"/g;
  return [...html.matchAll(rect)]
    .filter(([, classes]) => classes.split(" ").includes(cls))
    .map(([, , x, width]) => [Number(x), Number(width)]);
}

test("rows show only agree when all three groups agreed or passed", () => {
  const comment = commentWithVotes([[7, 0, 0], [16, 0, 0], [5, 0, 2]]);
  const rows = pictureButton(...comment);
  assert.doesNotMatch(bars(...comment), /class="d"/);
  assert.deepEqual(rectangles(rows, "dis"), []);
  assert.deepEqual(rectangles(rows, "agr"), [[1, 32], [1, 32], [1, 32]]);
});

test("rows show only disagree for four disagrees and stay empty for passes or no votes", () => {
  const comment = commentWithVotes([[0, 4, 0], [0, 0, 8], [0, 0, 0]]);
  const rows = pictureButton(...comment);
  assert.doesNotMatch(bars(...comment), /class="a"/);
  assert.deepEqual(rectangles(rows, "agr"), []);
  assert.deepEqual(rectangles(rows, "dis"), [[1, 32]]);
  assert.match(rows, /class="dis" x="1" y="0"/);
});

test("no bar is drawn paler for few votes, in any of the three drawings", () => {
  const [report, c] = commentWithVotes([[1, 1, 0], [0, 2, 3], [4, 0, 0]]);
  for (const drawing of ["rows", "lanes", "pile"]) assert.doesNotMatch(picture(report, c, drawing), /few/, drawing);
});

test("the bars can stand inside a button: spans only, all groups and each group", () => {
  const [report, c] = commentWithVotes([[3, 1, 4], [2, 6, 0], [5, 5, 1]]);
  const html = bars(report, c, "span");
  assert.doesNotMatch(html, /<div/);
  assert.equal(html.split("<span").length, html.split("</span>").length);
  assert.equal(html.split('class="fan"').length - 1, report.groups.length + 1);
  assert.match(html, /All groups/);
});

test("rows have no line down the middle", () => {
  const rows = pictureButton(...commentWithVotes([[3, 1, 4], [2, 6, 0], [5, 5, 1]]));
  assert.doesNotMatch(rows, /<line/);
  assert.doesNotMatch(rows, /class="half"/);
});

test("a mixed row divides at the agree share of the agrees and disagrees", () => {
  const rows = pictureButton(...commentWithVotes([[3, 1, 4], [0, 0, 0], [0, 0, 0]]));
  assert.deepEqual(rectangles(rows, "agr"), [[1, 24]]);
  assert.deepEqual(rectangles(rows, "dis"), [[25, 8]]);
});

for (const drawing of ["lanes", "pile"]) {
  test(`${drawing} places groups at their observed shares and omits a group without a share`, () => {
    for (const pass of [0, 2]) {
      const comment = commentWithVotes([[0, 4, 0], [0, 0, pass], [5, 0, 2]]);
      const html = pictureButton(...comment, drawing);
      if (drawing === "lanes") {
        assert.equal(rectangles(html, "band").length, 3);
        assert.deepEqual(rectangles(html, "ink"), [[0.5, 3], [30.5, 3]]);
      } else {
        assert.deepEqual(rectangles(html, "ink"), [[0.5, 5], [28.5, 5]]);
      }
    }
  });
}
