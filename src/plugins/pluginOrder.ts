export function movedBefore(ids: string[], id: string, target: string) {
  return reorderItem(ids, id, target, false);
}

export function reorderItem(ids: string[], from: string, target: string, after: boolean) {
  if (from === target || !ids.includes(from) || !ids.includes(target)) return ids;
  const result = ids.filter(id => id !== from);
  result.splice(result.indexOf(target) + (after ? 1 : 0), 0, from);
  return result;
}

export function moveItemByDirection(ids: string[], id: string, direction: -1 | 1) {
  const index = ids.indexOf(id);
  if (index < 0) return ids;
  const target = ids[index + direction];
  return target ? reorderItem(ids, id, target, direction > 0) : ids;
}
