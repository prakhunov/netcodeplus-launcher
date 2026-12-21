// What "Settings from another UT99" sends: the rows of the list the backend
// sent (import-preview.json, written by crates/host import::tests_wire) for
// the ticks and answers of each case in import-picks.json. The same backend
// test reads those picks with Import's own rule and writes what Import
// writes for each (import-choices.json), which the "After import" values
// must agree with.

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

import {
  afterValue,
  answer,
  answersFor,
  applyRequest,
  chooseRequest,
  picksOf,
  setGroup,
} from "../../src/ut99-import-pick.js";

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

// What Import writes for each case, by its name (ChoiceView).
const choices = JSON.parse(readFileSync("tests/wire/import-choices.json", "utf8")) as Record<
  string,
  { rows: { id: string; entries: Entry[] }[]; settings: number }
>;
const caseNamed = (name: string) => {
  const c = cases.find((x) => x.name === name);
  assert.notEqual(c, undefined, name);
  return c as PickCase;
};
const rowIds = preview.groups[0].rows.map((r) => r.id);
const [questionRow] = rowIds;

test("unticking the crosshair question's row counts as not answering, whichever is clicked first", () => {
  const unticked = caseNamed("question unticked").picks;
  for (const yes of [true, false]) {
    // Answer, then untick the row.
    let ticked = new Set(rowIds);
    let answers = answer(questionRow, yes, ticked, new Map());
    ticked.delete(questionRow);
    answers = answersFor(ticked, answers);
    assert.deepEqual([...answers], [], `answer ${yes}, then untick`);
    assert.deepEqual(picksOf(preview.groups, ticked, answers), unticked, `answer ${yes}, then untick`);
    // Untick the row, then try to answer: its choices are off.
    ticked = new Set(rowIds);
    ticked.delete(questionRow);
    answers = answer(questionRow, yes, ticked, answersFor(ticked, new Map()));
    assert.deepEqual([...answers], [], `untick, then answer ${yes}`);
    assert.deepEqual(picksOf(preview.groups, ticked, answers), unticked, `untick, then answer ${yes}`);
    // Ticking it again asks again.
    ticked.add(questionRow);
    assert.deepEqual(picksOf(preview.groups, ticked, answers), caseNamed("unanswered").picks, `tick again after ${yes}`);
  }
});

test("the group's box takes the answer back too, and ticking it again asks again", () => {
  for (const yes of [true, false]) {
    let ticked = new Set(rowIds);
    let answers = answer(questionRow, yes, ticked, new Map());
    ticked = setGroup(rowIds, ticked, false);
    answers = answersFor(ticked, answers);
    assert.deepEqual(picksOf(preview.groups, ticked, answers), caseNamed("group unticked").picks, `${yes}`);
    ticked = setGroup(rowIds, ticked, true);
    answers = answersFor(ticked, answers);
    assert.deepEqual(picksOf(preview.groups, ticked, answers), caseNamed("unanswered").picks, `${yes}`);
  }
});

test("each After import value is what Import writes at that setting", () => {
  const shown = preview.groups[0].rows.flatMap((r) => [...r.entries, ...(r.question?.no ?? [])]);
  const where = (e: Entry) => `${e.file}|${e.section}|${e.key}`.toLowerCase();
  for (const c of cases) {
    const choice = choices[c.name];
    assert.notEqual(choice, undefined, c.name);
    // What Import writes, setting by setting, the last row last.
    const writes = new Map(choice.rows.flatMap((r) => r.entries).map((e) => [where(e), e.yours] as const));
    for (const e of shown) {
      assert.equal(afterValue(choice.rows, e), writes.get(where(e)) ?? null, `${c.name}: ${where(e)}`);
    }
  }
  // With No, PG's pick and count replace this install's 3 and 12, also on
  // the crosshair list's own rows, which No leaves out; its own crosshair
  // there keeps this install's value.
  const list = preview.groups[0].rows[1].entries;
  const after = (name: string) => list.map((e) => afterValue(choices[name].rows, e));
  assert.deepEqual(after("no"), ["9", "20", null]);
  assert.deepEqual(after("yes"), ["1", "15", "MyXhair.Ring"]);
  for (const name of ["unanswered", "question unticked", "group unticked"]) {
    assert.deepEqual(after(name), [null, null, null], name);
  }
});
