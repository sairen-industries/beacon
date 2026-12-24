// The table scroller: a horizontally scrolling region around one table.
//
// Rationale: a wide table on a phone must scroll inside its own box, never
// widen the page (row 4.9). A scrolling box a keyboard user cannot reach is
// a box they cannot scroll, so the region takes focus (tabindex="0") and,
// being focusable, is named for a screen reader (role="region" plus an
// aria-label). Every screen that draws a table wraps it here, so the
// behaviour and the `.table-scroll` rule in style.css cannot drift apart.

/// A div.table-scroll holding `table`, with tabindex="0", role="region" and
/// an aria-label from the table's caption, else its own aria-label (the
/// callers set it to the heading of the section it sits in).
export function tableScroll(table: HTMLTableElement): HTMLDivElement {
  const wrap = document.createElement("div");
  wrap.className = "table-scroll";
  wrap.tabIndex = 0;
  wrap.setAttribute("role", "region");
  const label = table.caption?.textContent?.trim() || table.getAttribute("aria-label")?.trim() || "Table";
  wrap.setAttribute("aria-label", label);
  wrap.appendChild(table);
  return wrap;
}
