// ---- UT99 tab: which rows of the import list are sent ----------------------
//
// The parts of "Settings from another UT99" that decide what a group's box
// shows and what Import sends. A group's box shows three states: every row
// ticked, none, or some. A group with some rows ticked still sends those
// rows, so its box must not look empty.

export interface PickRow<E> {
  id: string;
  entries: E[];
  // Asked before the row is imported; No writes `no` instead of `entries`.
  // `key` names the question as shown and goes back with the answer.
  question: { key: string; no: E[] } | null;
}

export interface PickGroup<E> {
  group: string;
  rows: PickRow<E>[];
}

// A row as Import sends it: with its question's key as shown and the
// answer, null while unanswered.
export interface Pick<E> {
  id: string;
  entries: E[];
  answer?: { question: string; yes: boolean | null };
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

// What a row writes with the answer given to its question (`answers`, by
// row id): No writes the question's own settings.
export function rowEntries<E>(r: PickRow<E>, answers: ReadonlyMap<string, boolean>): E[] {
  return r.question && answers.get(r.id) === false ? r.question.no : r.entries;
}

// The rows Import sends: every ticked row of every group, in list order,
// whether its group is shown or hidden, each with its answer.
export function picksOf<E>(
  groups: PickGroup<E>[],
  ticked: ReadonlySet<string>,
  answers: ReadonlyMap<string, boolean>,
): Pick<E>[] {
  return groups
    .flatMap((g) => g.rows)
    .filter((r) => ticked.has(r.id))
    .map((r) =>
      r.question
        ? {
            id: r.id,
            entries: rowEntries(r, answers),
            answer: { question: r.question.key, yes: answers.get(r.id) ?? null },
          }
        : { id: r.id, entries: r.entries },
    );
}

// What the count before Import asks for (ut99_import_choose): the rows of
// the list `list` as Import would send them.
export function chooseRequest<E>(
  list: number,
  groups: PickGroup<E>[],
  ticked: ReadonlySet<string>,
  answers: ReadonlyMap<string, boolean>,
): { list: number; rows: Pick<E>[] } {
  return { list, rows: picksOf(groups, ticked, answers) };
}

// What Import sends (ut99_import_apply): the list shown, the digest of the
// files it was read from, and the same rows as the count before it.
export function applyRequest<E>(
  list: number,
  preview: { digest: string; groups: PickGroup<E>[] },
  ticked: ReadonlySet<string>,
  answers: ReadonlyMap<string, boolean>,
): { list: number; digest: string; rows: Pick<E>[] } {
  return { list, digest: preview.digest, rows: picksOf(preview.groups, ticked, answers) };
}
