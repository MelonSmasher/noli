const INLINE_FAVICON = /^data:image\//i;

export function toolActivityFaviconUrl(
  icon: {
    readonly faviconUrl?: string | undefined;
    readonly faviconUrlDark?: string | undefined;
  },
  appearance: "light" | "dark",
): string | null {
  const inline = (url: string | undefined) =>
    url && INLINE_FAVICON.test(url) ? url : null;
  return (appearance === "dark" ? inline(icon.faviconUrlDark) : null) ?? inline(icon.faviconUrl);
}
