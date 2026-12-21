import { useSyncExternalStore } from 'react';
import type { WorkbenchAdapter, WorkbenchSnapshot } from './types';

/** 把 adapter 的 store 语义接到 React。 */
export function useWorkbenchSnapshot(adapter: WorkbenchAdapter): WorkbenchSnapshot {
  return useSyncExternalStore(
    (cb) => adapter.subscribe(cb),
    () => adapter.getSnapshot(),
    () => adapter.getSnapshot(),
  );
}
