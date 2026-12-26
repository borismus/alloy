import { createContext, useContext } from 'react';

/**
 * Opens a VM thread's file (a path like `outputs/task/index.html`), or its
 * folder for its main file, in the file viewer. Provided by App; a file
 * chip without it renders as plain text.
 */
export const FileOpenerContext = createContext<((path: string) => void) | null>(null);

export const useFileOpener = () => useContext(FileOpenerContext);
