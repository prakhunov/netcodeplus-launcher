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
import { FIRST_REPAIR, installRequest, offerOf, repairAgain, type OfferSource, type Ut99PreviousBuild } from "../../src/ut99-wire.js";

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
