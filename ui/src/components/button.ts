// The button: primary, secondary or danger.
//
// Rationale: a <button> defaults to type="submit", so one dropped into a
// form submits it; this builder always sets type="button" (a form's own
// submit button is built as such on purpose). The variant is a class, so
// style.css owns how each looks.

/// A button[type=button].btn.btn-<variant> labelled `text`.
export function button(text: string, variant: "primary" | "secondary" | "danger"): HTMLButtonElement {
  const el = document.createElement("button");
  el.type = "button";
  el.className = `btn btn-${variant}`;
  el.textContent = text;
  return el;
}
