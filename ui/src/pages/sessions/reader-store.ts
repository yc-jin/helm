import { useCallback, useSyncExternalStore } from "react";

export type ReaderFullPart = { text: string; next: number | null; total: number; clipped?: boolean };

const IMAGE_LRU_CAP = 64;

function dataUrlToBlobUrl(dataUrl: string): string {
  if (!dataUrl.startsWith("data:") || typeof URL === "undefined" || typeof URL.createObjectURL !== "function") {
    return dataUrl;
  }
  const comma = dataUrl.indexOf(",");
  if (comma < 0) return dataUrl;
  const header = dataUrl.slice(5, comma);
  const semi = header.indexOf(";");
  const mime = semi >= 0 ? header.slice(0, semi) : header || "application/octet-stream";
  const isBase64 = header.includes(";base64");
  const payload = dataUrl.slice(comma + 1);
  try {
    if (!isBase64) {
      return URL.createObjectURL(new Blob([decodeURIComponent(payload)], { type: mime }));
    }
    const bin = atob(payload);
    const bytes = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
    return URL.createObjectURL(new Blob([bytes], { type: mime }));
  } catch {
    return dataUrl;
  }
}

function revokeIfBlob(url: string | undefined) {
  if (url && url.startsWith("blob:") && typeof URL !== "undefined" && typeof URL.revokeObjectURL === "function") {
    try { URL.revokeObjectURL(url); } catch { /* ignore */ }
  }
}

class KeyedChannel<K> {
  private byKey = new Map<K, Set<() => void>>();
  private any = new Set<() => void>();

  subscribe(key: K, listener: () => void): () => void {
    let set = this.byKey.get(key);
    if (!set) { set = new Set(); this.byKey.set(key, set); }
    set.add(listener);
    return () => {
      set!.delete(listener);
      if (set!.size === 0) this.byKey.delete(key);
    };
  }

  subscribeAll(listener: () => void): () => void {
    this.any.add(listener);
    return () => { this.any.delete(listener); };
  }

  emit(key: K) {
    const set = this.byKey.get(key);
    if (set) for (const fn of set) fn();
    for (const fn of this.any) fn();
  }

  emitAll() {
    for (const set of this.byKey.values()) for (const fn of set) fn();
    for (const fn of this.any) fn();
  }
}

export interface ReaderDetailStore {
  getImage(index: number): string | undefined;
  hasImage(index: number): boolean;
  setImageDataUrl(index: number, dataUrl: string): void;
  setPinnedImage(index: number | null): void;
  isImageFailed(index: number): boolean;
  setImageFailed(index: number, failed: boolean): void;
  subscribeImage(index: number, listener: () => void): () => void;

  getFull(slot: string): ReaderFullPart | undefined;
  setFull(slot: string, value: ReaderFullPart): void;
  subscribeFull(slot: string, listener: () => void): () => void;

  isOpened(index: number): boolean;
  setOpened(index: number, open: boolean): void;
  addOpenedMany(indices: Iterable<number>): void;
  subscribeOpened(index: number, listener: () => void): () => void;

  isProcessOpened(key: number): boolean;
  setProcessOpened(key: number, open: boolean): void;
  addProcessesMany(keys: Iterable<number>): void;
  subscribeProcess(key: number, listener: () => void): () => void;

  isRunOpened(key: string): boolean;
  setRunOpened(key: string, open: boolean): void;
  addRunsMany(keys: Iterable<string>): void;
  subscribeRun(key: string, listener: () => void): () => void;

  resetPartsAndImages(): void;
  resetAll(): void;
  dispose(): void;
}

export function createReaderDetailStore(): ReaderDetailStore {
  const images = new Map<number, string>();
  const failedImages = new Set<number>();
  const imageLru: number[] = [];
  let pinnedImage: number | null = null;
  const fulls = new Map<string, ReaderFullPart>();
  const opened = new Set<number>();
  const processes = new Set<number>();
  const runs = new Set<string>();

  const imageCh = new KeyedChannel<number>();
  const fullCh = new KeyedChannel<string>();
  const openedCh = new KeyedChannel<number>();
  const processCh = new KeyedChannel<number>();
  const runCh = new KeyedChannel<string>();

  const touchImageLru = (index: number) => {
    const pos = imageLru.indexOf(index);
    if (pos >= 0) imageLru.splice(pos, 1);
    imageLru.push(index);
  };

  const clearImages = () => {
    for (const url of images.values()) revokeIfBlob(url);
    images.clear();
    failedImages.clear();
    imageLru.length = 0;
  };

  return {
    getImage(index) {
      const url = images.get(index);
      if (url !== undefined) touchImageLru(index);
      return url;
    },
    hasImage: index => images.has(index),
    setPinnedImage(index) {
      pinnedImage = index;
      if (index !== null && images.has(index)) touchImageLru(index);
    },
    isImageFailed: index => failedImages.has(index),
    setImageFailed(index, failed) {
      const had = failedImages.has(index);
      if (had === failed) return;
      if (failed) failedImages.add(index); else failedImages.delete(index);
      imageCh.emit(index);
    },
    setImageDataUrl(index, dataUrl) {
      failedImages.delete(index);
      const prev = images.get(index);
      const url = dataUrlToBlobUrl(dataUrl);
      if (prev && prev !== url) revokeIfBlob(prev);
      images.set(index, url);
      touchImageLru(index);
      const evicted: number[] = [];
      let scan = 0;
      while (imageLru.length > IMAGE_LRU_CAP && scan < imageLru.length) {
        const candidate = imageLru[scan];
        if (candidate === index || candidate === pinnedImage) {
          scan++;
          continue;
        }
        imageLru.splice(scan, 1);
        revokeIfBlob(images.get(candidate));
        images.delete(candidate);
        evicted.push(candidate);
      }
      imageCh.emit(index);
      for (const drop of evicted) imageCh.emit(drop);
    },
    subscribeImage: (index, listener) => imageCh.subscribe(index, listener),

    getFull: slot => fulls.get(slot),
    setFull(slot, value) {
      fulls.set(slot, value);
      fullCh.emit(slot);
    },
    subscribeFull: (slot, listener) => fullCh.subscribe(slot, listener),

    isOpened: index => opened.has(index),
    setOpened(index, open) {
      const had = opened.has(index);
      if (had === open) return;
      if (open) opened.add(index); else opened.delete(index);
      openedCh.emit(index);
    },
    addOpenedMany(indices) {
      for (const index of indices) {
        if (!opened.has(index)) { opened.add(index); openedCh.emit(index); }
      }
    },
    subscribeOpened: (index, listener) => openedCh.subscribe(index, listener),

    isProcessOpened: key => processes.has(key),
    setProcessOpened(key, open) {
      const had = processes.has(key);
      if (had === open) return;
      if (open) processes.add(key); else processes.delete(key);
      processCh.emit(key);
    },
    addProcessesMany(keys) {
      for (const key of keys) {
        if (!processes.has(key)) { processes.add(key); processCh.emit(key); }
      }
    },
    subscribeProcess: (key, listener) => processCh.subscribe(key, listener),

    isRunOpened: key => runs.has(key),
    setRunOpened(key, open) {
      const had = runs.has(key);
      if (had === open) return;
      if (open) runs.add(key); else runs.delete(key);
      runCh.emit(key);
    },
    addRunsMany(keys) {
      for (const key of keys) {
        if (!runs.has(key)) { runs.add(key); runCh.emit(key); }
      }
    },
    subscribeRun: (key, listener) => runCh.subscribe(key, listener),

    resetPartsAndImages() {
      clearImages();
      fulls.clear();
      imageCh.emitAll();
      fullCh.emitAll();
    },
    resetAll() {
      pinnedImage = null;
      clearImages();
      fulls.clear();
      opened.clear();
      processes.clear();
      runs.clear();
      imageCh.emitAll();
      fullCh.emitAll();
      openedCh.emitAll();
      processCh.emitAll();
      runCh.emitAll();
    },
    dispose() {
      pinnedImage = null;
      clearImages();
      fulls.clear();
      opened.clear();
      processes.clear();
      runs.clear();
    },
  };
}

const NOOP_UNSUB = () => {};

export function useReaderImage(store: ReaderDetailStore, index: number | null): string | undefined {
  const subscribe = useCallback((listener: () => void) => (index === null ? NOOP_UNSUB : store.subscribeImage(index, listener)), [store, index]);
  const getSnapshot = useCallback(() => (index === null ? undefined : store.getImage(index)), [store, index]);
  return useSyncExternalStore(subscribe, getSnapshot, () => undefined);
}

export function useReaderImageFailed(store: ReaderDetailStore, index: number | null): boolean {
  const subscribe = useCallback((listener: () => void) => (index === null ? NOOP_UNSUB : store.subscribeImage(index, listener)), [store, index]);
  const getSnapshot = useCallback(() => (index === null ? false : store.isImageFailed(index)), [store, index]);
  return useSyncExternalStore(subscribe, getSnapshot, () => false);
}

export function useReaderFull(store: ReaderDetailStore, slot: string): ReaderFullPart | undefined {
  const subscribe = useCallback((listener: () => void) => store.subscribeFull(slot, listener), [store, slot]);
  const getSnapshot = useCallback(() => store.getFull(slot), [store, slot]);
  return useSyncExternalStore(subscribe, getSnapshot, () => undefined);
}

export function useReaderOpened(store: ReaderDetailStore, index: number): boolean {
  const subscribe = useCallback((listener: () => void) => store.subscribeOpened(index, listener), [store, index]);
  const getSnapshot = useCallback(() => store.isOpened(index), [store, index]);
  return useSyncExternalStore(subscribe, getSnapshot, () => false);
}

export function useReaderProcessOpened(store: ReaderDetailStore, key: number): boolean {
  const subscribe = useCallback((listener: () => void) => store.subscribeProcess(key, listener), [store, key]);
  const getSnapshot = useCallback(() => store.isProcessOpened(key), [store, key]);
  return useSyncExternalStore(subscribe, getSnapshot, () => false);
}

export function useReaderRunOpened(store: ReaderDetailStore, key: string): boolean {
  const subscribe = useCallback((listener: () => void) => store.subscribeRun(key, listener), [store, key]);
  const getSnapshot = useCallback(() => store.isRunOpened(key), [store, key]);
  return useSyncExternalStore(subscribe, getSnapshot, () => false);
}
