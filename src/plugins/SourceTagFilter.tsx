import type { SourceTag } from "./sourceTags";

export default function SourceTagFilter({ tags, value, label, onChange }: {
  tags: SourceTag[];
  value: string;
  label: string;
  onChange: (id: string) => void;
}) {
  return <label className="source-tag-filter">
    <span>{label}</span>
    <select aria-label={label} value={value} onChange={event => onChange(event.target.value)}>
      <option value="">全部标签</option>
      {tags.map(tag => <option key={tag.id} value={tag.id}>{tag.name}</option>)}
    </select>
  </label>;
}
