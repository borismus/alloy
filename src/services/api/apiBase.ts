/** The Alloy server's base URL: set by the desktop shell, or from the build, or '' for same-origin. */
export const getApiBase = (): string => {
  if (typeof window !== 'undefined' && (window as { __ALLOY_API_BASE__?: string }).__ALLOY_API_BASE__) {
    return (window as { __ALLOY_API_BASE__?: string }).__ALLOY_API_BASE__!;
  }
  return import.meta.env.VITE_API_URL || '';
};
