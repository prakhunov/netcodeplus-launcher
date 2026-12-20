// What "Settings from another UT99" sends: the rows of the list the backend
// sent (import-preview.json, written by crates/host import::tests_wire) for
// the ticks and answers of each case in import-picks.json. The same backend
// test reads those picks with Import's own rule.

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

import { applyRequest, chooseRequest, picksOf } from "../../src/ut99-import-pick.js";

interface Entry {
  file: string;
  section: string;
  key: string;
  now: string | null;
  old: string | null;
  yours: string;
}

// The list as the backend sends it: a question has its text and its key.
interface Preview {
  digest: string;
  groups: {
    group: string;
    rows: {
      id: string;
      entries: Entry[];
      question: { text: string; key: string; no_label: string | null; no: Entry[]; no_line: string; with: string[] } | null;
    }[];
  }[];
}

interface PickCase {
  name: string;
  ticked: string[];
  answers: Record<string, boolean>;
  picks: unknown[];
}

const preview = JSON.parse(readFileSync("tests/wire/import-preview.json", "utf8")) as Preview;
const cases = JSON.parse(readFileSync("tests/wire/import-picks.json", "utf8")) as PickCase[];
const answersOf = (c: PickCase) => new Map(Object.entries(c.answers));

test("each answer goes back with the question's key, never its text", () => {
  const question = preview.groups[0].rows[0].question;
  assert.notEqual(question?.key, question?.text, "the fixture's key must differ from its text");
  for (const c of cases) {
    const picks = picksOf(preview.groups, new Set(c.ticked), answersOf(c));
    for (const p of picks) if (p.answer) assert.equal(p.answer.question, question?.key, c.name);
    assert.deepEqual(picks, c.picks, c.name);
  }
});

test("Import sends the list, its digest and the rows the count was asked for", () => {
  for (const c of cases) {
    const ticked = new Set(c.ticked);
    const apply = applyRequest(7, preview, ticked, answersOf(c));
    assert.deepEqual(apply, { list: 7, digest: preview.digest, rows: c.picks }, c.name);
    assert.deepEqual(chooseRequest(7, preview.groups, ticked, answersOf(c)), { list: 7, rows: apply.rows }, c.name);
  }
});
