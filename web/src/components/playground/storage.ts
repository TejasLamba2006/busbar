// Saved conversations live in this browser only. IndexedDB holds the attachments and generated
// media as blobs, which localStorage cannot.
import type { Session } from './types'

const STORE = 'sessions'

function open(name: string): Promise<IDBDatabase> {
  return new Promise((resolve, reject) => {
    const req = indexedDB.open(name, 1)
    req.onupgradeneeded = () => req.result.createObjectStore(STORE, { keyPath: 'id' })
    req.onsuccess = () => resolve(req.result)
    req.onerror = () => reject(req.error)
  })
}

export interface SessionStore {
  list(): Promise<Session[]>
  put(session: Session): Promise<void>
  delete(id: string): Promise<void>
}

/** `owner` separates the operator's history from each client's on a shared browser. */
export async function openSessionStore(owner: string): Promise<SessionStore> {
  const db = await open(`playground:${owner}`)
  const run = <T>(mode: IDBTransactionMode, op: (store: IDBObjectStore) => IDBRequest<T>) =>
    new Promise<T>((resolve, reject) => {
      const tx = db.transaction(STORE, mode)
      const req = op(tx.objectStore(STORE))
      tx.oncomplete = () => resolve(req.result)
      tx.onerror = tx.onabort = () => reject(tx.error)
    })
  return {
    list: async () =>
      (await run<Session[]>('readonly', (s) => s.getAll())).sort((a, b) => b.updatedAt - a.updatedAt),
    put: async (session) => void (await run('readwrite', (s) => s.put(session))),
    delete: async (id) => void (await run('readwrite', (s) => s.delete(id))),
  }
}
