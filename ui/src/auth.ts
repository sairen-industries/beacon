// Single seam for routing an authentication failure to the token prompt.
//
// Rationale: every screen used to hand-roll `catch (e) { if (e instanceof
// UnauthorizedError) { ... } }` around each of its own API calls. One call
// site -- the edit-form URL pre-fill in targets.ts -- caught everything
// including UnauthorizedError in a bare `catch {}` meant only for "the
// pre-fill is best-effort," so a stale token there produced a blank field
// with no explanation instead of a prompt. Eight near-identical wirings is
// exactly the condition under which one silently drifts from the rest; this
// module is the one place that behavior lives now.

import { getToken, TooManyAttemptsError, UnauthorizedError } from "./api";
import { renderTokenPrompt, renderTokenRejected, renderTokenWait } from "./token-prompt";

/// Run an API call, routing an authentication failure to the token prompt
/// instead of letting it reach the caller's own error handling.
///
/// Returns the call's result on success, or `null` if a 401 was caught and
/// the prompt is now showing in `root` (replacing whatever was there).
/// `onRetry` is invoked once the operator submits a token that the prompt
/// itself does not verify -- the caller re-issues its own request (typically
/// by re-invoking its own render function) to find out whether it worked.
///
/// A 429 (BEACON is refusing every token from this address for a while) is
/// routed the same way, to the wait card: `null` is returned, and `onRetry`
/// runs when the operator presses "Try again". The stored token is kept: it
/// was refused with every other token, not rejected.
///
/// Any other error is rethrown, not swallowed: this helper exists to fix a
/// case where an auth failure was silently eaten, so it must not introduce
/// the same failure for ordinary outages. Callers keep their own try/catch
/// around `withAuth` (or above it) for that.
export async function withAuth<T>(
  root: HTMLElement,
  call: () => Promise<T>,
  onRetry: () => void,
): Promise<T | null> {
  try {
    return await call();
  } catch (err) {
    if (err instanceof UnauthorizedError) {
      // A stored token that still produced a 401 was rejected, not merely
      // absent: show the "not accepted" variant so the operator gets an
      // explicit way to clear it instead of resubmitting into the same wall.
      const render = getToken() ? renderTokenRejected : renderTokenPrompt;
      render(root, onRetry);
      return null;
    }
    if (err instanceof TooManyAttemptsError) {
      renderTokenWait(root, err.retryAfterSecs, onRetry);
      return null;
    }
    throw err;
  }
}
