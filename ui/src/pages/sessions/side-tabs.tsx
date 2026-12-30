import { memo, startTransition, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type KeyboardEvent, type RefObject } from "react";
import { IconAlertTriangle, IconExternalLink, IconFolder, IconListDetails, IconListTree, IconPhoto, IconTerminal2, IconX } from "@tabler/icons-react";
import { Badge, Button, CopyButton, DiffCount, EmptyState, FileMark, IconButton, SearchField, SideRow, TreeChevron, VirtualRows, fileNameTone, useHoverCard, TipCard } from "@ui/kit";
import { useSessionsHost, type TranscriptItem } from "@ui/data";
import { FileHistory } from "./file-history";
import { SessionOpenWith } from "./actions";
import { useReaderImage, useReaderImageFailed, type ReaderDetailStore } from "./reader-store";
import { byTurn, fileTree, ranCommands, referencedFiles, relativePath, sessionImages, turnLabel, turnName, type ChangedFile, type FileNode, type ReaderTurn, type ReferencedFile, type SessionImage } from "./turns";

function useFolds<T>() {
  const [shut, setShut] = useState(() => new Set<T>());
  const toggle = useCallback((key: T) => {
    setShut(previous => {
      const next = new Set(previous);
      if (!next.delete(key)) next.add(key);
      return next;
    });
  }, []);
  return { shut, isOpen: (key: T) => !shut.has(key), toggle };
}

/** Avoids instantiating 500+ Radix DropdownMenus at rest; upgrades to the full OpenWithMenu on pointer/focus. */
const LazyFileOpenWith = memo(function LazyFileOpenWith({
  sessionKey,
  filePath,
  armed,
  onArm,
}: {
  sessionKey: string;
  filePath: string;
  armed: boolean;
  onArm: () => void;
}) {
  const title = "用本机编辑器打开 " + filePath;
  if (armed) {
    return <SessionOpenWith sessionKey={sessionKey} enabled targetKind="file" filePath={filePath} title={title} />;
  }
  return <IconButton icon={IconExternalLink} size="compact" label={title} onClick={onArm} />;
});

function TurnHead({ turn, items, count, open, onToggle }: { turn: ReaderTurn; items: TranscriptItem[]; count: number; open: boolean; onToggle: () => void }) {
  const label = turnLabel(items, turn);
  return <SideRow lead={<TreeChevron open={open} />} expanded={open} onClick={onToggle} tail={count} title={label} attributes={{ "data-side-turn": String(turn.index) }}>
    <span className="flex min-w-0 gap-2"><span className="shrink-0 font-medium">{turnName(turn)}</span><span className="min-w-0 truncate text-muted-foreground">{label}</span></span>
  </SideRow>;
}

function Summary({ icon, label, aside }: { icon: typeof IconTerminal2; label: string; aside: React.ReactNode }) {
  const Icon = icon;
  return <SideRow lead={<Icon size={16} className="text-muted-foreground" aria-hidden />} tail={aside}><span className="font-medium">{label}</span></SideRow>;
}

const LONG = 100;

type FlatCommandRow =
  | { kind: "turn"; key: string; height: number; turn: ReaderTurn; count: number; open: boolean }
  | { kind: "cmd"; key: string; height: number; turn: ReaderTurn; entry: { index: number; text: string; failed: boolean; key: string } };

/** What the session ran, turn by turn, virtualized as a single flat O(1) list. */
export const CommandsTab = memo(function CommandsTab({ items, turns, turnOf, onGo, scrollRoot }: { items: TranscriptItem[]; turns: ReaderTurn[]; turnOf: Int32Array; onGo: (index: number) => void; scrollRoot: RefObject<HTMLDivElement | null> }) {
  const host = useSessionsHost(), [query, setQuery] = useState(""), [current, setCurrent] = useState<string | null>(null), needle = query.trim().toLowerCase(), folds = useFolds<number>(), { bind, layer } = useHoverCard();
  const all = useMemo(() => ranCommands(items), [items]);
  const shown = useMemo(() => needle ? all.filter(entry => entry.text.toLowerCase().includes(needle)) : all, [all, needle]);
  const failed = useMemo(() => all.reduce((n, entry) => n + (entry.failed ? 1 : 0), 0), [all]);
  const groups = useMemo(() => byTurn(shown.map((entry, at) => ({ ...entry, key: entry.index + ":" + at })), turnOf), [shown, turnOf]);
  const flatRows = useMemo<FlatCommandRow[]>(() => {
    const out: FlatCommandRow[] = [];
    for (const group of groups) {
      const open = folds.isOpen(group.turn);
      const turn = turns[group.turn];
      if (!turn) continue;
      out.push({ kind: "turn", key: "t:" + group.turn, height: 32, turn, count: group.entries.length, open });
      if (open) {
        for (const entry of group.entries) {
          out.push({ kind: "cmd", key: entry.key, height: entry.text.length > 64 ? 52 : 34, turn, entry });
        }
      }
    }
    return out;
  }, [groups, turns, folds.shut]);

  return <section className="flex min-w-0 flex-col gap-2" data-reader-side-list="commands">
    <SearchField value={query} onChange={value => setQuery(value.slice(0, 120))} maxLength={120} placeholder="筛选命令…" aria-label="筛选命令" variant="filled" />
    <div className="flex min-w-0 flex-col">
      <Summary icon={IconTerminal2} label="所有命令" aside={<>{failed ? <span className="ff-count-del" data-commands-failed>{failed + " 失败"}</span> : null}<span>{all.length + " 条"}</span></>} />
      <VirtualRows
        rows={flatRows}
        scrollRoot={scrollRoot}
        renderRow={row => {
          if (row.kind === "turn") {
            return <TurnHead key={row.key} turn={row.turn} items={items} count={row.count} open={row.open} onToggle={() => folds.toggle(row.turn.index)} />;
          }
          const { entry, turn } = row;
          const program = entry.text.match(/^\S+/)?.[0] ?? "";
          return <SideRow key={row.key} level={1} selected={current === entry.key} rowProps={entry.text.length > LONG ? bind(entry.key, () => <TipCard title={turnName(turn)} note={entry.text.slice(0, 1200)} />, "left") : undefined}
            lead={entry.failed ? <IconX size={14} className="ff-count-del" role="img" aria-label="失败" /> : <span className="w-3.5 text-center font-mono text-muted-foreground" aria-hidden>{"$"}</span>}
            onClick={() => { setCurrent(entry.key); onGo(entry.index); }} attributes={{ "data-outline-item": entry.key, "data-command-failed": entry.failed ? "" : undefined }}
            actions={<CopyButton size="compact" label="复制这条命令" onCopy={() => host.copyText(entry.text)} />}>
            <span className="line-clamp-3 wrap-anywhere font-mono" data-command-text><span className="font-medium">{program}</span><span className="text-muted-foreground">{entry.text.slice(program.length)}</span></span>
          </SideRow>;
        }}
      />
    </div>
    {!shown.length ? <span className="px-2 text-caption text-muted-foreground">{all.length ? "没有匹配的命令" : "这次会话没有跑命令"}</span> : null}
    {layer}
  </section>;
});

type FlatFailureRow =
  | { kind: "turn"; key: string; height: number; turn: ReaderTurn; count: number; open: boolean }
  | { kind: "fail"; key: string; height: number; entry: { index: number; name: string; summary: string; said: string } };

/** What failed, turn by turn, virtualized. */
export const FailuresTab = memo(function FailuresTab({ items, turns, turnOf, failures, onGo, scrollRoot }: { items: TranscriptItem[]; turns: ReaderTurn[]; turnOf: Int32Array; failures: number[]; onGo: (index: number) => void; scrollRoot?: RefObject<HTMLDivElement | null> }) {
  const host = useSessionsHost(), [query, setQuery] = useState(""), [current, setCurrent] = useState<number | null>(null), needle = query.trim().toLowerCase(), folds = useFolds<number>();
  const entries = useMemo(() => failures.map(index => { const tool = items[index].tool!; return { index, name: tool.name, summary: tool.summary, said: tool.output?.split("\n").map(line => line.trim()).find(Boolean)?.slice(0, 240) ?? "" }; }), [failures, items]);
  const shown = useMemo(() => needle ? entries.filter(entry => [entry.name, entry.summary, entry.said].some(text => text.toLowerCase().includes(needle))) : entries, [entries, needle]);
  const groups = useMemo(() => byTurn(shown, turnOf), [shown, turnOf]);
  const flatRows = useMemo<FlatFailureRow[]>(() => {
    const out: FlatFailureRow[] = [];
    for (const group of groups) {
      const open = folds.isOpen(group.turn);
      const turn = turns[group.turn];
      if (!turn) continue;
      out.push({ kind: "turn", key: "t:" + group.turn, height: 32, turn, count: group.entries.length, open });
      if (open) {
        for (const entry of group.entries) {
          out.push({ kind: "fail", key: "f:" + entry.index, height: entry.said ? 66 : 44, entry });
        }
      }
    }
    return out;
  }, [groups, turns, folds.shut]);

  const spread = useMemo(() => new Set(failures.map(index => turnOf[index])).size, [failures, turnOf]);

  if (!failures.length) return <EmptyState message="这次会话没有失败的步骤。" />;
  return <section className="flex min-w-0 flex-col gap-2" data-reader-side-list="failures">
    {failures.length > 5 ? <SearchField value={query} onChange={value => setQuery(value.slice(0, 120))} maxLength={120} placeholder="筛选失败…" aria-label="筛选失败" variant="filled" /> : null}
    <div className="flex min-w-0 flex-col">
      <Summary icon={IconAlertTriangle} label={failures.length + " 次失败"} aside={"涉及 " + spread + " 轮"} />
      <VirtualRows
        rows={flatRows}
        scrollRoot={scrollRoot}
        renderRow={row => {
          if (row.kind === "turn") {
            return <TurnHead key={row.key} turn={row.turn} items={items} count={row.count} open={row.open} onToggle={() => folds.toggle(row.turn.index)} />;
          }
          const { entry } = row;
          return <SideRow key={row.key} level={1} selected={current === entry.index} title={entry.summary}
            lead={<IconX size={14} className="ff-count-del" aria-hidden />} onClick={() => { setCurrent(entry.index); onGo(entry.index); }} attributes={{ "data-outline-item": String(entry.index) }}
            actions={<CopyButton size="compact" label="复制错误" onCopy={() => host.copyText([entry.summary, entry.said].filter(Boolean).join("\n"))} />}
            below={<>
              {entry.summary && entry.summary !== entry.name ? <span className="line-clamp-2 wrap-anywhere font-mono text-muted-foreground">{entry.summary}</span> : null}
              {entry.said ? <span className="ff-count-del line-clamp-2 wrap-anywhere font-mono" data-failure-said>{entry.said}</span> : null}
            </>}>
            <span className="font-medium">{entry.name}</span>
          </SideRow>;
        }}
      />
    </div>
    {!shown.length ? <span className="px-2 text-caption text-muted-foreground">{"没有匹配的失败"}</span> : null}
  </section>;
});

const KIND_WORDS: Record<ChangedFile["kind"], string> = { add: "新增", delete: "删除", edit: "修改" };
const REF_SOURCE_LABEL = { read: "读取", attached: "附件", cited: "引用" } as const;

const FileRow = memo(function FileRow({ entry, name, below, level, selected, sessionKey, onFile, bind }: { entry: ChangedFile; name: string; below?: string; level: number; selected: boolean; sessionKey: string; onFile: (path: string) => void; bind: ReturnType<typeof useHoverCard>["bind"] }) {
  const [armed, setArmed] = useState(false);
  const hoverProps = bind("file:" + entry.path, () => (
    <TipCard
      title={entry.path}
      rows={[
        { key: "kind", label: "状态", value: KIND_WORDS[entry.kind] },
        { key: "calls", label: "改动", value: entry.calls + " 次" },
        { key: "lines", label: "行数", value: <DiffCount added={entry.added} removed={entry.removed} /> },
      ]}
    />
  ), "left");
  return <SideRow level={level} selected={selected} onClick={() => onFile(entry.path)} lead={<FileMark path={entry.path} />} aria-label={name + "，" + KIND_WORDS[entry.kind]}
    tail={<DiffCount added={entry.added} removed={entry.removed} />} attributes={{ "data-outline-item": entry.path, "data-file-kind": entry.kind }}
    actions={<LazyFileOpenWith sessionKey={sessionKey} filePath={entry.path} armed={armed} onArm={() => setArmed(true)} />}
    rowProps={{
      ...hoverProps,
      onPointerEnter: event => { if (!armed) setArmed(true); hoverProps.onPointerEnter(event); },
      onFocus: event => { if (!armed) setArmed(true); hoverProps.onFocus(event); },
    }}
    below={below ? <span className="wrap-anywhere text-muted-foreground" data-file-folder>{below}</span> : undefined}>
    <span className={"block wrap-anywhere " + fileNameTone(entry.kind)} data-file-name>{name}</span>
  </SideRow>;
});

const RefFileRow = memo(function RefFileRow({ entry, dir, turnText, sessionKey, onGo }: { entry: ReferencedFile; dir: string; turnText: string; sessionKey: string; onGo: (index: number) => void }) {
  const [armed, setArmed] = useState(false);
  return <SideRow
    level={1}
    lead={<FileMark path={entry.path} />}
    tail={<Badge tone="neutral">{REF_SOURCE_LABEL[entry.source]}</Badge>}
    onClick={() => onGo(entry.indices[0])}
    title={entry.path}
    attributes={{ "data-ref-file": entry.path }}
    rowProps={{
      onPointerEnter: () => { if (!armed) setArmed(true); },
      onFocus: () => { if (!armed) setArmed(true); },
    }}
    actions={<LazyFileOpenWith sessionKey={sessionKey} filePath={entry.path} armed={armed} onArm={() => setArmed(true)} />}
    below={<span className="wrap-anywhere text-muted-foreground">{[dir, turnText].filter(Boolean).join(" · ")}</span>}
  >
    <span className="block wrap-anywhere text-foreground">{entry.name}</span>
  </SideRow>;
});

let flatFiles = false;
const kbCompact = (bytes: number) => bytes >= 1048576 ? (bytes / 1048576).toFixed(1) + " MB" : bytes > 0 ? Math.max(1, Math.round(bytes / 1024)) + " KB" : "";

const GalleryTile = memo(function GalleryTile({
  entry,
  turnLabelText,
  detailStore,
  observeTile,
  onLoadImage,
  onPreview,
  onGo,
}: {
  entry: SessionImage;
  turnLabelText: string;
  detailStore: ReaderDetailStore;
  observeTile: (node: HTMLElement | null, index: number) => void;
  onLoadImage: (index: number) => void;
  onPreview: (index: number) => void;
  onGo: (index: number) => void;
}) {
  const src = useReaderImage(detailStore, entry.index);
  const failed = useReaderImageFailed(detailStore, entry.index);
  const nodeRef = useRef<HTMLDivElement | null>(null);
  const refCb = useCallback((node: HTMLDivElement | null) => {
    nodeRef.current = node;
    observeTile(node, entry.index);
  }, [observeTile, entry.index]);

  // Re-arm observation if an image is evicted from LRU or cleared on reload while mounted.
  useEffect(() => {
    if (!src && !failed && nodeRef.current) {
      observeTile(nodeRef.current, entry.index);
    }
  }, [src, failed, observeTile, entry.index]);

  const sizeText = kbCompact(entry.bytes);
  return (
    <div ref={refCb} className="ff-gallery-tile flex min-w-0 flex-col gap-1.5 rounded-xl bg-surface-2 p-1.5" data-gallery-image={entry.index}>
      <button
        type="button"
        onClick={() => failed ? onLoadImage(entry.index) : onPreview(entry.index)}
        aria-label={failed ? `重试加载：${turnLabelText}` : `查看大图：${turnLabelText} ${entry.from === "user" ? "用户图片" : "回复图片"}`}
        className="relative flex aspect-video w-full cursor-pointer items-center justify-center overflow-hidden rounded-lg bg-card outline-none focus-visible:ring-2 focus-visible:ring-ring"
      >
        {src ? (
          <img src={src} alt={turnLabelText} loading="lazy" decoding="async" className="h-full w-full object-cover" />
        ) : (
          <span className="flex flex-col items-center gap-1 text-micro text-muted-foreground">
            <IconPhoto size={18} aria-hidden />
            <span>{failed ? "加载失败 · 点击重试" : (sizeText || "加载中…")}</span>
          </span>
        )}
      </button>
      <div className="flex min-w-0 items-center justify-between gap-1 px-0.5">
        <span className="min-w-0 truncate text-micro text-muted-foreground">
          {`${turnLabelText} · ${entry.from === "user" ? "你" : "回复"}${sizeText ? " · " + sizeText : ""}`}
        </span>
        <Button variant="ghost" size="compact" onClick={() => onGo(entry.index)}>{"定位"}</Button>
      </div>
    </div>
  );
});

type FlatAssetRow =
  | { kind: "all"; key: string; height: number }
  | { kind: "changed-head"; key: string; height: number; open: boolean; count: number }
  | { kind: "dir"; key: string; height: number; dirKey: string; name: string; level: number; open: boolean }
  | { kind: "changed-file"; key: string; height: number; entry: ChangedFile; name: string; below?: string; level: number }
  | { kind: "ref-head"; key: string; height: number; open: boolean; count: number }
  | { kind: "ref-file"; key: string; height: number; entry: ReferencedFile; dir: string; turnText: string };

/** Unified "Files & Images" asset panel: O(1) flat virtualized file tree + shared-observer image gallery. */
export const FilesTab = memo(function FilesTab({
  files,
  items,
  turns,
  turnOf,
  file,
  onFile,
  onAll,
  onGo,
  detailStore,
  onLoadImage,
  onPreviewImage,
  cwd,
  project,
  sessionKey,
  slot,
  canOpen,
  historyAsk,
  scrollRoot,
}: {
  files: ChangedFile[];
  items: TranscriptItem[];
  turns: ReaderTurn[];
  turnOf: Int32Array;
  file: string | null;
  onFile: (path: string) => void;
  onAll: () => void;
  onGo: (index: number) => void;
  detailStore: ReaderDetailStore;
  onLoadImage: (index: number) => void;
  onPreviewImage: (index: number) => void;
  cwd: string | null;
  project: string | null;
  sessionKey: string;
  slot: number;
  canOpen: boolean;
  historyAsk: number;
  scrollRoot: RefObject<HTMLDivElement | null>;
}) {
  const [query, setQuery] = useState(""), needle = query.trim().toLowerCase(), folds = useFolds<string>(), { bind, layer } = useHoverCard();
  const changedSet = useMemo(() => new Set(files.map(f => f.path.replace(/\\/g, "/").toLowerCase())), [files]);
  const refFiles = useMemo(() => referencedFiles(items, turnOf, changedSet), [items, turnOf, changedSet]);
  const gallery = useMemo(() => sessionImages(items, turnOf), [items, turnOf]);
  const totalFiles = files.length + refFiles.length;
  const [assetView, setAssetView] = useState<"files" | "images">(() => totalFiles === 0 && gallery.length > 0 ? "images" : "files");
  useEffect(() => {
    if (assetView === "images" && gallery.length === 0 && totalFiles > 0) setAssetView("files");
  }, [assetView, gallery.length, totalFiles]);

  const shown = useMemo(() => needle ? files.filter(entry => relativePath(entry.path, cwd).toLowerCase().includes(needle)) : files, [files, needle, cwd]);
  const shownRef = useMemo(() => needle ? refFiles.filter(entry => relativePath(entry.path, cwd).toLowerCase().includes(needle) || entry.name.toLowerCase().includes(needle)) : refFiles, [refFiles, needle, cwd]);
  const tree = useMemo(() => fileTree(shown, cwd), [shown, cwd]);
  const added = useMemo(() => files.reduce((sum, entry) => sum + entry.added, 0), [files]);
  const removed = useMemo(() => files.reduce((sum, entry) => sum + entry.removed, 0), [files]);
  const chosen = file ? files.find(entry => entry.path === file) ?? null : null;
  const [flat, setFlat] = useState(flatFiles);

  // Single shared IntersectionObserver for the entire image gallery (1 observer instead of N=61+).
  // Track mounted tiles in a Map so ref callbacks that fire before useLayoutEffect still get observed immediately.
  const galleryObserverRef = useRef<IntersectionObserver | null>(null);
  const mountedTilesRef = useRef<Map<number, HTMLElement>>(new Map());
  const tileIndexMap = useRef<WeakMap<Element, number>>(new WeakMap());
  const onLoadImageRef = useRef(onLoadImage);
  onLoadImageRef.current = onLoadImage;
  useLayoutEffect(() => {
    if (assetView !== "images") return;
    const obs = new IntersectionObserver(entries => {
      for (const entry of entries) {
        if (!entry.isIntersecting) continue;
        const idx = tileIndexMap.current.get(entry.target);
        obs.unobserve(entry.target);
        if (idx !== undefined && !detailStore.hasImage(idx)) {
          onLoadImageRef.current(idx);
        }
      }
    }, { root: scrollRoot.current, rootMargin: "220px 0px" });
    galleryObserverRef.current = obs;
    for (const [idx, node] of mountedTilesRef.current) {
      if (!detailStore.hasImage(idx) && !detailStore.isImageFailed(idx)) {
        tileIndexMap.current.set(node, idx);
        obs.observe(node);
      }
    }
    return () => { obs.disconnect(); galleryObserverRef.current = null; };
  }, [assetView, scrollRoot, detailStore]);

  const observeTile = useCallback((node: HTMLElement | null, index: number) => {
    const prev = mountedTilesRef.current.get(index);
    if (prev && prev !== node) {
      galleryObserverRef.current?.unobserve(prev);
      mountedTilesRef.current.delete(index);
    }
    if (!node) return;
    mountedTilesRef.current.set(index, node);
    tileIndexMap.current.set(node, index);
    if (!detailStore.hasImage(index) && !detailStore.isImageFailed(index)) {
      galleryObserverRef.current?.observe(node);
    }
  }, [detailStore]);

  // Flatten all visible changed tree/flat files + referenced files into one O(1) virtualizable array.
  const flatAssetRows = useMemo<FlatAssetRow[]>(() => {
    const out: FlatAssetRow[] = [];
    const rootOpen = folds.isOpen(":root");
    const refOpen = folds.isOpen(":refs");
    if (files.length) {
      out.push({ kind: "all", key: ":all", height: 32 });
      out.push({ kind: "changed-head", key: ":root", height: 32, open: rootOpen, count: shown.length });
      if (rootOpen) {
        if (flat) {
          for (const entry of shown) {
            const parts = relativePath(entry.path, cwd).split("/");
            const below = parts.slice(0, -1).join("/");
            out.push({ kind: "changed-file", key: "f:" + entry.path, height: below ? 50 : 32, entry, name: parts[parts.length - 1], below, level: 0 });
          }
        } else {
          const visit = (nodes: FileNode[], level: number) => {
            for (const node of nodes) {
              if (!node.file) {
                const open = folds.isOpen(node.key);
                out.push({ kind: "dir", key: "d:" + node.key, height: 32, dirKey: node.key, name: node.name, level, open });
                if (open) visit(node.children, level + 1);
              } else {
                out.push({ kind: "changed-file", key: "f:" + node.file.path, height: 32, entry: node.file, name: node.name, level });
              }
            }
          };
          visit(tree, 1);
        }
      }
    }
    if (refFiles.length) {
      out.push({ kind: "ref-head", key: ":refs", height: 32, open: refOpen, count: shownRef.length });
      if (refOpen) {
        for (const entry of shownRef) {
          const rel = relativePath(entry.path, cwd);
          const dir = rel.includes("/") ? rel.slice(0, rel.lastIndexOf("/")) : "";
          const turnText = turns[entry.firstTurn] ? turnName(turns[entry.firstTurn]) : "开头";
          out.push({ kind: "ref-file", key: "r:" + entry.path, height: 48, entry, dir, turnText });
        }
      }
    }
    return out;
  }, [files.length, shown, flat, tree, refFiles.length, shownRef, cwd, turns, folds.shut]);

  if (!totalFiles && !gallery.length) return <EmptyState message="本次会话未涉及文件或图片。" />;

  const switchAssetView = (next: "files" | "images", focusTarget?: HTMLElement | null) => {
    startTransition(() => setAssetView(next));
    focusTarget?.focus();
  };
  const onAssetTabKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (event.nativeEvent.isComposing) return;
    if (!["ArrowLeft", "ArrowRight", "Home", "End"].includes(event.key)) return;
    event.preventDefault();
    const next: "files" | "images" =
      event.key === "Home" ? "files" :
      event.key === "End" ? "images" :
      assetView === "files" ? "images" : "files";
    const targetBtn = event.currentTarget.querySelector<HTMLButtonElement>(`[data-asset-tab="${next}"]`);
    switchAssetView(next, targetBtn);
  };

  return <section className="flex min-h-full min-w-0 flex-col gap-2" data-reader-side-list="files">
    <div className="flex shrink-0 items-center gap-1" role="tablist" aria-label="切换文件或图片" data-reader-asset-switch onKeyDown={onAssetTabKeyDown}>
      <button
        type="button"
        role="tab"
        data-asset-tab="files"
        aria-selected={assetView === "files"}
        tabIndex={assetView === "files" ? 0 : -1}
        className="ff-reader-subtab"
        onClick={() => switchAssetView("files")}
      >
        <span>{"文件"}</span>
        {totalFiles ? <span className="text-micro tabular-nums text-muted-foreground">{totalFiles}</span> : null}
      </button>
      <button
        type="button"
        role="tab"
        data-asset-tab="images"
        aria-selected={assetView === "images"}
        tabIndex={assetView === "images" ? 0 : -1}
        className="ff-reader-subtab"
        onClick={() => switchAssetView("images")}
      >
        <span>{"图片"}</span>
        {gallery.length ? <span className="text-micro tabular-nums text-muted-foreground">{gallery.length}</span> : null}
      </button>
    </div>
    {assetView === "images" ? (
      gallery.length ? (
        <div className="grid grid-cols-2 gap-2" data-reader-image-gallery>
          {gallery.map(img => (
            <GalleryTile
              key={img.index}
              entry={img}
              turnLabelText={turns[img.turnIndex] ? turnName(turns[img.turnIndex]) : "开头"}
              detailStore={detailStore}
              observeTile={observeTile}
              onLoadImage={onLoadImage}
              onPreview={onPreviewImage}
              onGo={onGo}
            />
          ))}
        </div>
      ) : <EmptyState message="本次会话没有包含图片。" />
    ) : (
      <>
        {project ? <div className="flex min-w-0 shrink-0 items-center gap-2 px-1 py-0.5 text-caption text-foreground" title={cwd ?? project} data-files-workspace><IconFolder size={15} className="shrink-0 text-muted-foreground" aria-hidden /><span className="min-w-0 flex-1 truncate font-medium">{project}</span>{cwd ? <SessionOpenWith sessionKey={sessionKey} enabled targetKind="dir" title={"用本机编辑器打开项目目录：" + cwd} /> : null}</div> : null}
        <div className="flex shrink-0 items-center gap-1">
          <div className="min-w-0 flex-1"><SearchField value={query} onChange={value => setQuery(value.slice(0, 120))} maxLength={120} placeholder="筛选文件…" aria-label="筛选文件" variant="filled" /></div>
          {files.length ? <span data-files-layout data-flat={flat || undefined}><IconButton icon={flat ? IconListTree : IconListDetails} label={flat ? "按文件夹显示" : "平铺显示"} onClick={() => { flatFiles = !flat; startTransition(() => setFlat(!flat)); }} /></span> : null}
        </div>
        <div className="flex min-w-0 flex-1 flex-col">
          <VirtualRows
            rows={flatAssetRows}
            scrollRoot={scrollRoot}
            renderRow={row => {
              if (row.kind === "all") {
                return <SideRow key={row.key} lead={<IconListDetails size={16} className="text-muted-foreground" aria-hidden />} selected={!file} onClick={onAll} tail={<DiffCount added={added} removed={removed} />} attributes={{ "data-files-all": "" }}><span className="font-medium">{"所有更改"}</span></SideRow>;
              }
              if (row.kind === "changed-head") {
                return <SideRow key={row.key} lead={<TreeChevron open={row.open} />} expanded={row.open} onClick={() => folds.toggle(":root")} tail={row.count} attributes={{ "data-files-root": "" }}>{"已更改的文件"}</SideRow>;
              }
              if (row.kind === "dir") {
                return <SideRow key={row.key} level={row.level} lead={<TreeChevron open={row.open} />} expanded={row.open} onClick={() => folds.toggle(row.dirKey)} title={row.name} attributes={{ "data-file-dir": row.dirKey }}><span className="block truncate">{row.name}</span></SideRow>;
              }
              if (row.kind === "changed-file") {
                return <FileRow key={row.key} entry={row.entry} name={row.name} below={row.below} level={row.level} selected={file === row.entry.path} sessionKey={sessionKey} onFile={onFile} bind={bind} />;
              }
              if (row.kind === "ref-head") {
                return <SideRow key={row.key} lead={<TreeChevron open={row.open} />} expanded={row.open} onClick={() => folds.toggle(":refs")} tail={row.count} attributes={{ "data-files-refs": "" }}>{"已读取与附件"}</SideRow>;
              }
              return <RefFileRow key={row.key} entry={row.entry} dir={row.dir} turnText={row.turnText} sessionKey={sessionKey} onGo={onGo} />;
            }}
          />
          {!shown.length && !shownRef.length ? <span className="px-2 py-1 text-caption text-muted-foreground">{"没有匹配的文件"}</span> : null}
        </div>
        {chosen ? <div className="sticky bottom-0 flex min-w-0 flex-col bg-card" data-file-chosen>
          <FileHistory key={chosen.path} sessionKey={sessionKey} path={chosen.path} slot={slot} canOpen={canOpen} ask={historyAsk} />
        </div> : null}
      </>
    )}
    {layer}
  </section>;
});
