// KaTeX's stylesheet and math fonts ride with the plugin, so neither is in the
// startup bundle. Without the stylesheet the HTML tree renders in the UI sans
// font with broken fraction bars and radicals. The historical scroll bug that
// kept it out is guarded in MarkdownContent.css (.katex-display overflow rules).
import 'katex/dist/katex.min.css';

export { default } from 'rehype-katex';
