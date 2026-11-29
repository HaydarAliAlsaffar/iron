// Shown under a title in lists: the host of an address, or the text itself if it is not one.
export function hostOf(url: string): string {
  try {
    return new URL(url).host || url;
  } catch {
    return url;
  }
}
