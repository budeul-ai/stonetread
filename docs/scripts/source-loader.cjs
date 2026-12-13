// Tokenize the real SDK files at build time. The browser only needs colored text.
module.exports = async function sourceLoader(source) {
  const {codeToTokensBase} = await import('shiki');
  const lang = this.resourcePath.endsWith('.py') ? 'python' : 'rust';
  const lines = await codeToTokensBase(source.trimEnd(), {lang, theme: 'github-dark'});
  return JSON.stringify(lines.map(line => line.map(({content, color}) => [content, color])));
};
