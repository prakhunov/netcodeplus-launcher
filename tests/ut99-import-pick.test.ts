// What a group's box in the import list shows and what Import sends.
// Run with: node --test tests/
import assert from "node:assert/strict";
import { test } from "node:test";

import { groupBox, picksOf, selectedText, setGroup } from "../src/ut99-import-pick.ts";

// Key binds as a list makes them: Q (a bind of the player's own) is ticked,
// E (a bind that changes a fixed setting) is not.
const groups = [
  {
    group: "key_binds",
    rows: [
      { id: "User.ini|Engine.Input|Q", entries: ["Q"], ticked: true },
      { id: "User.ini|Engine.Input|E", entries: ["E"], ticked: false },
      { id: "User.ini|Engine.Input|MouseButton4", entries: ["MB4"], ticked: true },
    ],
  },
  {
    group: "hud",
    rows: [{ id: "User.ini|Engine.HUD|HudMode", entries: ["HudMode"], ticked: true }],
  },
];

const ids = (group: string): string[] => groups.find((g) => g.group === group)!.rows.map((r) => r.id);
const initial = (): Set<string> => new Set(groups.flatMap((g) => g.rows).filter((r) => r.ticked).map((r) => r.id));
const sent = (ticked: ReadonlySet<string>): string[] => picksOf(groups, ticked).map((p) => p.id);

test("a group with some rows ticked shows that, with a count, and sends them", () => {
  const ticked = initial();
  const box = groupBox(ids("key_binds"), ticked);
  assert.equal(box.state, "some");
  assert.equal(selectedText(box), "2 of 3 selected");
  assert.equal(groupBox(ids("hud"), ticked).state, "all");
  assert.deepEqual(sent(ticked), ["User.ini|Engine.Input|Q", "User.ini|Engine.Input|MouseButton4", "User.ini|Engine.HUD|HudMode"]);
  assert.deepEqual(
    picksOf(groups, ticked).map((p) => p.entries),
    [["Q"], ["MB4"], ["HudMode"]],
  );
});

test("unticking one row keeps the group mixed and sends the rest", () => {
  const ticked = initial();
  ticked.delete("User.ini|Engine.Input|Q");
  const box = groupBox(ids("key_binds"), ticked);
  assert.equal(box.state, "some");
  assert.equal(selectedText(box), "1 of 3 selected");
  assert.deepEqual(sent(ticked), ["User.ini|Engine.Input|MouseButton4", "User.ini|Engine.HUD|HudMode"]);
});

test("the group's box sets every row of it, and only of it", () => {
  const all = setGroup(ids("key_binds"), initial(), true);
  assert.equal(groupBox(ids("key_binds"), all).state, "all");
  assert.equal(selectedText(groupBox(ids("key_binds"), all)), "");
  assert.equal(sent(all).length, 4);
  const none = setGroup(ids("key_binds"), all, false);
  assert.equal(groupBox(ids("key_binds"), none).state, "none");
  assert.deepEqual(sent(none), ["User.ini|Engine.HUD|HudMode"]);
});
