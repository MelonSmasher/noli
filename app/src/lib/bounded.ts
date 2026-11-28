/**
 * Runs `run` over `items` with at most `limit` calls in flight; results keep
 * input order. After a failure no further item starts, and the first error
 * rejects once the calls already in flight have settled.
 */
export async function mapBounded<T, R>(items: readonly T[], limit: number, run: (item: T, index: number) => Promise<R>): Promise<R[]> {
  const results = new Array<R>(items.length);
  const state: { next: number; failure?: { error: unknown } } = { next: 0 };
  const worker = async () => {
    while (!state.failure && state.next < items.length) {
      const index = state.next++;
      try { results[index] = await run(items[index]!, index); }
      catch (error) { state.failure ??= { error }; }
    }
  };
  await Promise.all(Array.from({ length: Math.max(1, Math.min(limit, items.length)) }, worker));
  if (state.failure) throw state.failure.error;
  return results;
}
