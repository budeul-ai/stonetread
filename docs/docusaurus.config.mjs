import { fileURLToPath } from 'node:url';
import { themes } from 'prism-react-renderer';
import { visit } from 'unist-util-visit';
import sdkTabs from './src/sdk-tabs.mjs';
import quickstartPlugin from './scripts/quickstart-runner.mjs';

const site = new URL(process.env.DOCS_URL || 'http://127.0.0.1:3000');
const repository = 'https://github.com/budeul-ai/stonetread';
const baseUrl = site.pathname.replace(/\/?$/, '/');

function linkStandaloneDesign() {
  return (tree) => {
    visit(tree, 'link', (link) => {
      link.url = link.url.replace(
        /^(?:(?:\.\.\/)?design\/)?python-api\.html(?=[?#]|$)/,
        `${site.origin}${baseUrl}design/python-api.html`,
      );
    });
  };
}

/** @type {import('@docusaurus/types').Config} */
const config = {
  title: 'StoneTread',
  favicon: 'img/stonetread.svg',
  url: site.origin,
  baseUrl,
  // GitHub Pages serves each route directly from its own index.html.
  trailingSlash: Boolean(process.env.DOCS_URL),
  onBrokenLinks: 'throw',
  onBrokenAnchors: 'throw',
  i18n: {
    defaultLocale: 'ko',
    locales: ['ko'],
  },
  markdown: {
    format: 'detect',
    hooks: {
      onBrokenMarkdownLinks: 'throw',
    },
  },
  plugins: [quickstartPlugin, () => ({
    name: 'handbook-source',
    configureWebpack: () => ({
      module: { rules: [
        { resourceQuery: /^\?handbook-source$/, type: 'asset/source' },
        { resourceQuery: /^\?home-code$/, type: 'json',
          loader: fileURLToPath(new URL('./scripts/source-loader.cjs', import.meta.url)) },
      ] },
    }),
  })],
  presets: [
    ['classic', {
      docs: {
        path: '.',
        include: ['*.md', '{components,examples,demos,design,reference}/**/*.{md,mdx}'],
        routeBasePath: '/',
        sidebarPath: './sidebars.mjs',
        beforeDefaultRemarkPlugins: [linkStandaloneDesign, sdkTabs],
      },
      blog: false,
      theme: { customCss: './src/custom.css' },
    }],
  ],
  themeConfig: {
    navbar: {
      title: 'StoneTread',
      logo: {alt: '', src: 'img/stonetread.svg'},
      items: [
        { type: 'doc', docId: 'examples/quickstart', label: '빠른 시작', position: 'left' },
        { type: 'doc', docId: 'components/index', label: 'Components', position: 'left' },
        { type: 'doc', docId: 'design/api', label: 'API 레퍼런스', position: 'left' },
        { href: repository, label: 'GitHub', position: 'right' },
      ],
    },
    prism: {
      theme: themes.github,
      darkTheme: themes.vsDark,
      additionalLanguages: ['bash', 'rust', 'python', 'sql', 'toml'],
    },
  },
};

export default config;
