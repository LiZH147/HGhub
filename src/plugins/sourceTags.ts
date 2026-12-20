export interface SourceTag {
  id: string;
  name: string;
  sourceIds: string[];
}

const storageKey = "hpp.sourceTags";

export function readSourceTags(): SourceTag[] {
  try {
    const value: unknown = JSON.parse(localStorage.getItem(storageKey) ?? "[]");
    if (!Array.isArray(value)) return [];
    return value.filter((tag): tag is SourceTag =>
      tag && typeof tag.id === "string" && typeof tag.name === "string" &&
      Array.isArray(tag.sourceIds) && tag.sourceIds.every((id: unknown) => typeof id === "string")
    );
  } catch {
    return [];
  }
}

export function writeSourceTags(tags: SourceTag[]) {
  localStorage.setItem(storageKey, JSON.stringify(tags));
}
