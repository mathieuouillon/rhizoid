// @ts-check
import { themes } from 'prism-react-renderer';
import rustdoc from './src/rustdoc.mjs';

const repository = 'https://github.com/mathieuouillon/rhizoid';

/** @type {import('@docusaurus/types').Config} */
export default {
  title: 'rhizoid',
  tagline: 'Read and write CERN ROOT files in pure Rust',
  favicon: 'img/mark.svg',
  url: 'https://mathieuouillon.github.io',
  baseUrl: '/rhizoid/',
  trailingSlash: true,
  organizationName: 'mathieuouillon',
  projectName: 'rhizoid',
  onBrokenLinks: 'throw',
  onBrokenAnchors: 'throw',
  i18n: { defaultLocale: 'en', locales: ['en'] },
  markdown: {
    // `.md` is CommonMark: `Vec<f32>` is not a JSX tag.
    format: 'detect',
    mermaid: true,
    hooks: { onBrokenMarkdownLinks: 'throw', onBrokenMarkdownImages: 'throw' },
  },
  themes: ['@docusaurus/theme-mermaid'],
  presets: [
    [
      'classic',
      /** @type {import('@docusaurus/preset-classic').Options} */
      ({
        docs: {
          routeBasePath: '/',
          sidebarPath: './sidebars.js',
          editUrl: `${repository}/edit/main/website/`,
          beforeDefaultRemarkPlugins: [rustdoc],
        },
        blog: false,
        theme: { customCss: './src/custom.css' },
      }),
    ],
  ],
  themeConfig:
    /** @type {import('@docusaurus/preset-classic').ThemeConfig} */
    ({
      colorMode: { respectPrefersColorScheme: true },
      docs: { sidebar: { hideable: true } },
      navbar: {
        title: 'rhizoid',
        logo: { alt: '', src: 'img/mark.svg' },
        items: [
          { to: '/getting-started/quick-start/', label: 'Quick start', position: 'left' },
          { to: '/guides/reading-trees/', label: 'Guides', position: 'left' },
          { to: '/cookbook/skim/', label: 'Cookbook', position: 'left' },
          { to: '/internals/architecture/', label: 'How it works', position: 'left' },
          { to: '/testing/overview/', label: 'Tests', position: 'left' },
          { to: '/benchmarks/results/', label: 'Benchmarks', position: 'left' },
          { href: 'https://mathieuouillon.github.io/rhizoid/api/rhizoid_io/', label: 'API', position: 'right' },
          { href: repository, label: 'GitHub', position: 'right' },
        ],
      },
      footer: {
        links: [
          {
            title: 'Project',
            items: [
              { label: 'Repository', href: repository },
              { label: 'Changelog', href: `${repository}/blob/main/CHANGELOG.md` },
              { label: 'Contributing', href: `${repository}/blob/main/CONTRIBUTING.md` },
              { label: 'Security', href: `${repository}/blob/main/SECURITY.md` },
            ],
          },
          {
            title: 'ROOT files elsewhere',
            items: [
              { label: 'ROOT', href: 'https://root.cern' },
              { label: 'uproot', href: 'https://uproot.readthedocs.io' },
            ],
          },
        ],
        copyright:
          'MIT licence. An independent project, not affiliated with CERN or the ROOT team.',
      },
      prism: {
        theme: themes.github,
        darkTheme: themes.vsDark,
        additionalLanguages: ['toml', 'bash'],
      },
      tableOfContents: { minHeadingLevel: 2, maxHeadingLevel: 3 },
    }),
};
