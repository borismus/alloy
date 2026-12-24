import { createContext, useContext } from 'react';

/**
 * Opens a vault file (a path like `outputs/task/index.html`) in the Files
 * view. Provided by App; a file chip without it renders as plain text.
 */
export const FileOpenerContext = createContext<((path: string) => void) | null>(null);

export const useFileOpener = () => useContext(FileOpenerContext);
