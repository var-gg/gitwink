let nextHistoryDemandId = 0;
const HISTORY_DEMAND_SEQUENCE_KEY = "gitwink.historyDemandSequence";

export function allocateHistoryDemandId(): number {
  let persisted = 0;
  try {
    persisted = Number(sessionStorage.getItem(HISTORY_DEMAND_SEQUENCE_KEY)) || 0;
  } catch {
    // Sandboxed test/webview storage can be unavailable; the in-memory and
    // wall-clock components still keep this process monotonic.
  }
  nextHistoryDemandId = Math.max(
    nextHistoryDemandId + 1,
    persisted + 1,
    Date.now() * 1_000,
  );
  try {
    sessionStorage.setItem(
      HISTORY_DEMAND_SEQUENCE_KEY,
      String(nextHistoryDemandId),
    );
  } catch {}
  return nextHistoryDemandId;
}
