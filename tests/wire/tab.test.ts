// What the UT99 tab sends with Install, Update, Clean reinstall, Repair and
// Apply sensitivity. selected-build.json and previous-build.json are what
// the backend sends (written by its tests_wire tests); offers.json and
// mouse-apply.json are what the tab must send, read by those same tests as
// the commands read them.

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

import { errorText } from "../../src/ut99-format.js";
import { applyCall, mouseRequest, type MouseBoxes, type Ut99MouseBasis } from "../../src/ut99-sens-wire.js";
import {
  FIRST_REPAIR,
  GAME_KNOWN,
  gameHeading,
  gameLine,
  installRequest,
  lookFailed,
  offerOf,
  reinstallAfterQuestion,
  reinstallOffer,
  reinstallQuestion,
  repairAgain,
  type GameLook,
  type OfferSource,
  type Ut99PreviousBuild,
} from "../../src/ut99-wire.js";

const read = (name: string): unknown => JSON.parse(readFileSync(`tests/wire/${name}`, "utf8"));

const selected = read("selected-build.json") as NonNullable<OfferSource["selected"]>;
const offers = read("offers.json") as { build: unknown; files: unknown };
const previous = read("previous-build.json") as Ut99PreviousBuild;
const mouse = read("mouse-apply.json") as {
  basis: Ut99MouseBasis;
  cases: { name: string; boxes: MouseBoxes; call: unknown }[];
};

test("Install and Update offer the selected build, or files only when it is current", () => {
  const build = offerOf({ selected, up_to_date: false }, null, false);
  assert.deepEqual(build, offers.build);
  assert.deepEqual(offerOf({ selected, up_to_date: true }, null, true), offers.files);
  assert.deepEqual(installRequest(false, "C:\\Games\\UT99", build!), {
    command: "ut99_install",
    args: { path: "C:\\Games\\UT99", offer: offers.build },
  });
  assert.deepEqual(installRequest(true, null, build!), {
    command: "ut99_reinstall",
    args: { offer: offers.build },
  });
});

test("no offer when the tab can't name one: the tab shows Check for updates", () => {
  assert.equal(offerOf(null, null, false), null);
  assert.equal(offerOf({ selected, up_to_date: false }, "offline", false), null);
  assert.equal(offerOf({ selected: null, up_to_date: false }, null, false), null);
  // Files only while the build is not current would update nothing.
  assert.equal(offerOf({ selected, up_to_date: false }, null, true), null);
});

test("Repair sends the previous build back exactly as received, and the runtime yes as a boolean", () => {
  const asked = repairAgain(FIRST_REPAIR, { previous, runtime: true });
  assert.deepEqual(asked, { consent: previous, runtimeConsent: true });
  assert.equal(JSON.stringify(asked.consent), JSON.stringify(previous));
  // A later question keeps the earlier answers.
  assert.deepEqual(repairAgain(asked, { previous: null, runtime: false }), { consent: previous, runtimeConsent: true });
  assert.deepEqual(FIRST_REPAIR, { consent: null, runtimeConsent: false });
});

test("Apply sensitivity sends the distance and shared boxes only when typed, the basis unchanged", () => {
  for (const c of mouse.cases) {
    const req = mouseRequest("cm", c.boxes, mouse.basis);
    assert.equal(typeof req, "object", `${c.name}: ${String(req)}`);
    if (typeof req === "string") continue;
    assert.deepEqual(applyCall(req), c.call, c.name);
  }
});

test("a refusal sent as an object is logged by its sentence", () => {
  assert.equal(errorText({ kind: "other", message: "The list changed." }), "The list changed.");
  assert.equal(errorText("That folder isn't there to open."), "That folder isn't there to open.");
});

test("Clean reinstall names the build in its question and sends that build, only while it is still on offer", () => {
  const before = reinstallOffer({ selected, up_to_date: false }, null);
  if (!before) throw new Error("no build to reinstall");
  assert.deepEqual(before, offers.build);
  const question = reinstallQuestion(before);
  assert.equal(question.startsWith(`Make a clean install of ${selected.tag} (`), true, question);
  assert.equal(question.includes(selected.arch === "windows-amd64" ? "(64-bit)" : "(32-bit)"), true, question);
  // Nothing changed while the question was open: the build asked about.
  assert.deepEqual(reinstallAfterQuestion(before, reinstallOffer({ selected, up_to_date: false }, null)), before);
  // A check that ended meanwhile with another build, another archive or
  // another architecture, or that is still running or failed: nothing.
  const other = { ...selected, tag: `${selected.tag}-next` };
  assert.equal(reinstallAfterQuestion(before, reinstallOffer({ selected: other, up_to_date: false }, null)), null);
  const rebuilt = { ...selected, sha256: "0".repeat(64) };
  assert.equal(reinstallAfterQuestion(before, reinstallOffer({ selected: rebuilt, up_to_date: false }, null)), null);
  const arch = selected.arch === "windows-amd64" ? "windows-x86" : "windows-amd64";
  assert.equal(reinstallAfterQuestion(before, reinstallOffer({ selected: { ...selected, arch }, up_to_date: false }, null)), null);
  assert.equal(reinstallAfterQuestion(before, reinstallOffer(null, null)), null);
  assert.equal(reinstallAfterQuestion(before, reinstallOffer({ selected, up_to_date: false }, "offline")), null);
  // No build to name: no Clean reinstall.
  assert.equal(reinstallOffer(null, null), null);
  assert.equal(reinstallOffer({ selected: null, up_to_date: false }, null), null);
  assert.equal(reinstallOffer({ selected, up_to_date: true }, "offline"), null);
});

// What the heading and the line under it say, for a game that runs or not.
function shown(look: GameLook, running: boolean): [string | null, string | null] {
  return [gameHeading(look, false, running), gameLine(look, false, running)];
}

const UNKNOWN_LINE =
  "The launcher can't tell whether Unreal Tournament is running. Click Check for updates to look again.";

test("after three looks without an answer the tab says it can't tell, until a poll or Check for updates answers", () => {
  // Each answer that ends it: the game poll, or the status a Check for
  // updates reads; both hand the tab the same known state.
  for (const answeredBy of ["poll", "Check for updates"]) {
    let look: GameLook = GAME_KNOWN;
    look = lookFailed(look, false);
    look = lookFailed(look, false);
    assert.equal(look.unknown, false, answeredBy);
    // Known as stopped so far: the heading says nothing about the game.
    assert.deepEqual(shown(look, false), [null, null], answeredBy);
    look = lookFailed(look, false);
    assert.equal(look.unknown, true, answeredBy);
    // Never "Game running" while it can't tell, whatever was known before.
    for (const running of [false, true]) {
      assert.deepEqual(shown(look, running), ["Can't tell if the game is running", UNKNOWN_LINE], answeredBy);
    }
    // More failures change nothing.
    assert.deepEqual(lookFailed(look, false), { failures: 4, unknown: true });
    // Answered: running. The warning is gone with the state that made it.
    look = GAME_KNOWN;
    assert.deepEqual(shown(look, true), [
      "Game running",
      "Close UT99 to change settings, import files or install updates.",
    ], answeredBy);
    // Then stopped: nothing about the game.
    assert.deepEqual(shown(look, false), [null, null], answeredBy);
  }
});

test("a launch whose wait is over without an answer can't tell at once; Launching is said while it waits", () => {
  assert.equal(lookFailed(GAME_KNOWN, true).unknown, true);
  assert.equal(gameHeading(GAME_KNOWN, true, false), "Launching…");
  assert.equal(gameLine(GAME_KNOWN, true, false), "Close UT99 to change settings, import files or install updates.");
});
