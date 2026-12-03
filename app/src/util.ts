// Shown under a title in lists: the host of an address, or the text itself if it is not one.
export function hostOf(url: string): string {
  try {
    return new URL(url).host || url;
  } catch {
    return url;
  }
}

export type FolderInfo = { id: number; parent_id: number | null; name: string; created_ms: number; bookmarks: number; folders: number; digest: string };

// What Delete folder asks, once, before it removes a folder that holds something.
export function folderAsk(f: FolderInfo): string {
  const parts: string[] = [];
  if (f.bookmarks) parts.push(`${f.bookmarks} bookmark${f.bookmarks === 1 ? '' : 's'}`);
  if (f.folders) parts.push(`${f.folders} folder${f.folders === 1 ? '' : 's'}`);
  return `Delete "${f.name}"? Its ${parts.join(' and ')} go too.`;
}

// Folders in tree order (a folder, then what is in it), each with its depth and its path as text.
export function folderTree(all: FolderInfo[]): { f: FolderInfo; depth: number; label: string }[] {
  const out: { f: FolderInfo; depth: number; label: string }[] = [];
  const walk = (parent: number | null, depth: number, prefix: string) => {
    const kids = all.filter((f) => f.parent_id === parent).sort((a, b) => a.name.localeCompare(b.name));
    for (const f of kids) {
      const label = prefix ? `${prefix} / ${f.name}` : f.name;
      out.push({ f, depth, label });
      if (depth < 32) walk(f.id, depth + 1, label);
    }
  };
  walk(null, 0, '');
  return out;
}
