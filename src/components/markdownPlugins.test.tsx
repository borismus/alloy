import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, render, waitFor } from '@testing-library/react';

afterEach(cleanup);

describe('math and code highlighting load on first use', () => {
  it('renders a message as text first, then with math and highlighting once loaded', async () => {
    vi.resetModules();
    const { MarkdownContent } = await import('./MarkdownContent');
    const { container } = render(<MarkdownContent content={'Area: $\\pi r^2$\n\n```js\nconst x = 1;\n```'} />);
    // The text is readable at once.
    expect(container.textContent).toContain('const x = 1;');
    await waitFor(() => expect(container.querySelector('.katex')).not.toBeNull());
    await waitFor(() => expect(container.querySelector('code.hljs .hljs-keyword')).not.toBeNull());
  });

  it('tells which messages need math or highlighting', async () => {
    vi.resetModules();
    const plugins = await import('./markdownPlugins');
    expect(plugins.needsMath('Just words.')).toBe(false);
    expect(plugins.needsHighlight('Just words, and `inline code`.')).toBe(false);
    expect(plugins.needsHighlight('Look:\n```py\nprint(1)\n```')).toBe(true);
    expect(plugins.needsMath('Costs \\$5 or $x$')).toBe(true);
  });
});
