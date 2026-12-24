// Types for Vite's `?raw` imports of CSS files.
//
// Rationale: the contrast test reads tokens.css as text (`tokens.css?raw`)
// so the check runs over the exact file the browser loads; tsc needs to
// know such an import is a string.

declare module "*.css?raw" {
  const css: string;
  export default css;
}
