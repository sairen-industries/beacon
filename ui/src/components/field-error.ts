// A form field's error line, under the field.
//
// Rationale: the settings screen and the schema-driven target form both put
// a field's error under it, announce it when it appears and tie it to the
// input for assistive technology (`aria-invalid`, `aria-describedby`). One
// builder and one show/clear function keep the two forms the same.

/// A p.field-error for the control with id `inputId`: id
/// `<inputId>-error`, role="alert", hidden until `showFieldError` fills it.
export function fieldError(inputId: string): HTMLParagraphElement {
  const error = document.createElement("p");
  error.className = "field-error";
  error.id = `${inputId}-error`;
  error.setAttribute("role", "alert");
  error.hidden = true;
  return error;
}

/// Show `text` in `error` under `input`, or clear it when `text` is null.
export function showFieldError(input: HTMLInputElement | HTMLSelectElement, error: HTMLElement, text: string | null): void {
  error.textContent = text ?? "";
  error.hidden = text === null;
  if (text === null) {
    input.removeAttribute("aria-invalid");
    input.removeAttribute("aria-describedby");
  } else {
    input.setAttribute("aria-invalid", "true");
    input.setAttribute("aria-describedby", error.id);
  }
}
