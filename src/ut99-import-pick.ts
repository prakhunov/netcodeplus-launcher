// ---- UT99 tab: which rows of the import list are sent ----------------------
//
// The parts of "Settings from another UT99" that decide what a group's box
// shows and what Import sends, kept free of the page so they can be checked
// on their own (tests/ut99-import-pick.test.ts). A group's box shows three
// states: every row ticked, none, or some. A group with some rows ticked
// still sends those rows, so its box must not look empty.

export interface PickRow<E> {
  id: string;
  entries: E[];
}

export interface PickGroup<E> {
  group: string;
  rows: PickRow<E>[];
}

export type BoxState = "all" | "some" | "none";

export interface GroupBox {
  state: BoxState;
  // How many of the group's rows are ticked, and how many it has.
  on: number;
  total: number;
}

// What the box of a group with these row ids shows.
export function groupBox(ids: string[], ticked: ReadonlySet<string>): GroupBox {
  const on = ids.filter((id) => ticked.has(id)).length;
  const state: BoxState = on === 0 ? "none" : on === ids.length ? "all" : "some";
  return { state, on, total: ids.length };
}

// The text beside a group whose box shows "some": "2 of 5 selected".
// Empty for the other two states, which the box itself shows.
export function selectedText(box: GroupBox): string {
  return box.state === "some" ? `${box.on} of ${box.total} selected` : "";
}

// The ticked rows after the group's box was clicked: every row of it on, or
// every row of it off. Rows of other groups stay as they are.
export function setGroup(ids: string[], ticked: ReadonlySet<string>, on: boolean): Set<string> {
  const next = new Set(ticked);
  for (const id of ids) {
    if (on) next.add(id);
    else next.delete(id);
  }
  return next;
}

// The rows Import sends: every ticked row of every group, in list order,
// whether its group is shown or hidden.
export function picksOf<E>(groups: PickGroup<E>[], ticked: ReadonlySet<string>): { id: string; entries: E[] }[] {
  return groups
    .flatMap((g) => g.rows)
    .filter((r) => ticked.has(r.id))
    .map((r) => ({ id: r.id, entries: r.entries }));
}
