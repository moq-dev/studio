/**
 * Browser storage that forgets rather than fails. A browser can deny it, and
 * even reading the global throws then, or it can be full. That only costs
 * remembering something past a reload.
 *
 * @module
 */

/** The part of `Storage` the pages use. */
export type Store = Pick<Storage, "getItem" | "setItem" | "removeItem">;

function safe(storage: () => Storage): Store {
	const attempt = <T>(use: (storage: Storage) => T, otherwise: T): T => {
		try {
			return use(storage());
		} catch {
			return otherwise;
		}
	};
	return {
		getItem: (key) => attempt((storage) => storage.getItem(key), null),
		setItem: (key, value) => attempt((storage) => storage.setItem(key, value), undefined),
		removeItem: (key) => attempt((storage) => storage.removeItem(key), undefined),
	};
}

/** Kept until the tab closes. */
export const session = safe(() => sessionStorage);
/** Kept by this browser. */
export const local = safe(() => localStorage);
