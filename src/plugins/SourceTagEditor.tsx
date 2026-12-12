import { useEffect, useId, useRef, useState, type KeyboardEvent, type ReactNode } from "react";
import { IChevronDown, IClose } from "../icons";
import type { SourceTag } from "./sourceTags";
import { registerBackHandler } from "../back";
import { useHost } from "./HostContext";

function TagDialog({ title, close, children }: { title: string; close: () => void; children: ReactNode }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const heading = useId();

  useEffect(() => {
    const element = dialog.current!;
    element.showModal();
    const unregister = registerBackHandler(() => { close(); return true; }, 30);
    return () => { unregister(); element.close(); };
  }, [close]);

  return <dialog ref={dialog} className="source-tag-dialog" aria-labelledby={heading}
    onCancel={event => { event.preventDefault(); close(); }}>
    <h2 id={heading}>{title}</h2>
    {children}
  </dialog>;
}

export function SourceTagAssignmentDialog({ source, close }: {
  source: { id: string; name: string };
  close: () => void;
}) {
  return <TagDialog title={"设置标签 · " + source.name} close={close}>
    <SourceTagInput sourceId={source.id} inDialog />
    <footer className="source-tag-actions">
      <button type="button" onClick={close}>完成</button>
    </footer>
  </TagDialog>;
}

export function SourceTagInput({ sourceId, inDialog = false }: { sourceId: string; inDialog?: boolean }) {
  const { sourceTags, saveSourceTags } = useHost();
  const [error, setError] = useState("");
  const commit = (tags: SourceTag[]) => {
    try {
      saveSourceTags(tags);
      setError("");
    } catch {
      setError("无法保存标签，请重试");
    }
  };
  return <>
    <SourceTagSelect tags={sourceTags} sourceId={sourceId} inDialog={inDialog}
      toggle={tag => {
        const sourceIds = tag.sourceIds.includes(sourceId)
          ? tag.sourceIds.filter(id => id !== sourceId)
          : [...tag.sourceIds, sourceId];
        commit(sourceTags.map(item => item.id === tag.id ? { ...item, sourceIds } : item));
      }} />
    {error && <p className="hpp-error" role="alert">{error}</p>}
  </>;
}

export function SourceTagEditor({ close }: { close: () => void }) {
  const { sourceTags, saveSourceTags } = useHost();
  const [draft, setDraft] = useState(sourceTags);
  const [name, setName] = useState("");
  const [error, setError] = useState("");

  const add = (trimmed: string) => {
    if (draft.some(tag => tag.name.trim() === trimmed)) {
      setError("该标签名称已存在");
      return;
    }
    setDraft([...draft, { id: crypto.randomUUID(), name: trimmed, sourceIds: [] }]);
    setName("");
    setError("");
  };
  const save = () => {
    const tags = draft.map(tag => ({ ...tag, name: tag.name.trim() }));
    const names = tags.map(tag => tag.name);
    if (names.some(value => !value) || new Set(names).size !== names.length) {
      setError("请输入不同且非空的标签名称");
      return;
    }
    try {
      saveSourceTags(tags);
      close();
    } catch {
      setError("无法保存标签，请重试");
    }
  };

  return <TagDialog title="管理标签" close={close}>
      <div className="source-tag-fields">
        {draft.map(tag => <div key={tag.id} className="source-tag-field">
          <input aria-label={(sourceTags.find(item => item.id === tag.id)?.name ?? tag.name) + " · 标签名称"}
            value={tag.name} onChange={event => setDraft(draft.map(item => item.id === tag.id ? { ...item, name: event.target.value } : item))} />
          <button type="button" aria-label={tag.name + " · 删除标签"} onClick={() => setDraft(draft.filter(item => item.id !== tag.id))}>删除</button>
        </div>)}
      </div>
      <form className="source-tag-field" onSubmit={event => { event.preventDefault(); add(name.trim()); }}>
        <input value={name} onChange={event => setName(event.target.value)} placeholder="新标签名称" aria-label="新标签名称" />
        <button type="submit" disabled={!name.trim()}>新建标签</button>
      </form>
    {error && <p className="hpp-error" role="alert">{error}</p>}
    <footer className="source-tag-actions">
      <button type="button" onClick={close}>取消</button>
      <button type="button" className="primary" onClick={save}>保存</button>
    </footer>
  </TagDialog>;
}

function SourceTagSelect({ tags, sourceId, inDialog, toggle }: {
  tags: SourceTag[];
  sourceId: string;
  inDialog: boolean;
  toggle: (tag: SourceTag) => void;
}) {
  const [query, setQuery] = useState("");
  const [expanded, setExpanded] = useState(false);
  const [active, setActive] = useState(-1);
  const input = useRef<HTMLInputElement>(null);
  const listId = useId();
  const name = query.trim();
  const term = name.toLocaleLowerCase();
  const available = tags.filter(tag => tag.name.toLocaleLowerCase().includes(term));
  const selected = tags.filter(tag => tag.sourceIds.includes(sourceId));
  const exactMatch = available.findIndex(tag => tag.name.toLocaleLowerCase() === term);
  const optionCount = available.length;
  const optionId = (index: number) => listId + "-" + index;

  const closeMenu = () => {
    setExpanded(false);
    setActive(-1);
  };
  const choose = (index: number) => {
    toggle(available[index]);
    setQuery("");
    setActive(-1);
    input.current?.focus();
  };

  const handleKey = (event: KeyboardEvent<HTMLInputElement>) => {
    if (event.nativeEvent.isComposing) return;
    if (event.key === "Escape" && expanded) {
      event.preventDefault();
      closeMenu();
    } else if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault();
      setExpanded(true);
      if (!optionCount) return;
      const next = event.key === "ArrowDown"
        ? (active + 1) % optionCount
        : active <= 0 ? optionCount - 1 : active - 1;
      setActive(next);
      requestAnimationFrame(() => document.getElementById(optionId(next))?.scrollIntoView({ block: "nearest" }));
    } else if (event.key === "Enter") {
      event.preventDefault();
      if (!expanded) {
        setExpanded(true);
        return;
      }
      const index = active >= 0 ? active : exactMatch;
      if (index >= 0) choose(index);
    }
  };

  return <div className={inDialog ? undefined : "source-tag-select-inline"}
    onBlur={event => {
      if (!inDialog && !event.currentTarget.contains(event.relatedTarget)) closeMenu();
    }}>
    <div className="source-tag-input">
      {selected.map(tag => <span className="source-tag-chip" key={tag.id}>
        <span>{tag.name}</span>
        <button type="button" aria-label={"移除标签 " + tag.name} onClick={() => {
          toggle(tag);
          input.current?.focus();
        }}><IClose size={13} /></button>
      </span>)}
      <input ref={input} role="combobox" aria-label="标签" aria-autocomplete="list"
        aria-expanded={expanded} aria-controls={listId}
        aria-activedescendant={expanded && active >= 0 ? optionId(active) : undefined}
        autoComplete="off" placeholder="搜索标签" value={query}
        onFocus={() => setExpanded(true)} onClick={() => setExpanded(true)}
        onChange={event => { setQuery(event.target.value); setActive(-1); setExpanded(true); }}
        onKeyDown={handleKey} />
      <button type="button" className="source-tag-chevron" tabIndex={-1}
        aria-label={expanded ? "收起可选标签" : "展开可选标签"}
        onMouseDown={event => event.preventDefault()} onClick={() => {
          if (expanded) closeMenu();
          else {
            input.current?.focus();
            setExpanded(true);
          }
        }}><IChevronDown size={16} /></button>
    </div>
    <div className="source-tag-options" hidden={!expanded}>
      <div id={listId} role="listbox" aria-label="可选标签" aria-multiselectable="true">
        {available.map((tag, index) => {
          const checked = tag.sourceIds.includes(sourceId);
          return <div id={optionId(index)} key={tag.id} role="option" aria-selected={checked}
            data-active={active === index} onMouseDown={event => event.preventDefault()} onClick={() => choose(index)}>
            <span>{tag.name}</span>{checked && <span aria-hidden="true">✓</span>}
          </div>;
        })}

      </div>
      {!optionCount && <p role="status">{tags.length ? "没有匹配的标签" : "请先在插件中心的「管理标签」中新建标签"}</p>}
    </div>
  </div>;
}
