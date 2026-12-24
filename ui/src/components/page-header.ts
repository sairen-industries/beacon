// The page header: a screen's title, the lines that describe it and the
// screen's actions.
//
// Rationale: every screen opens the same way, so one builder keeps the
// heading level (one h1 per screen) and the layout classes the same. A
// screen hands over its meta lines as elements (the target page's status
// pill, URL and uptime lines), so it never reaches into this markup.

/// A header.page-header: div.page-title holding the h1 and then `meta` in
/// order, then div.page-actions when there are actions.
export function pageHeader(
  title: string,
  opts: { meta?: HTMLElement[]; actions?: HTMLElement[] } = {},
): HTMLElement {
  const header = document.createElement("header");
  header.className = "page-header";

  const heading = document.createElement("h1");
  heading.textContent = title;

  const titleBlock = document.createElement("div");
  titleBlock.className = "page-title";
  titleBlock.appendChild(heading);
  if (opts.meta) titleBlock.append(...opts.meta);
  header.appendChild(titleBlock);

  if (opts.actions && opts.actions.length > 0) {
    const actions = document.createElement("div");
    actions.className = "page-actions";
    actions.append(...opts.actions);
    header.appendChild(actions);
  }
  return header;
}
