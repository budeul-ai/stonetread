import { visit } from 'unist-util-visit';

function isLabel(node, label) {
  const [strong] = node?.children ?? [];
  return node?.type === 'paragraph' && node.children.length === 1 &&
    strong.type === 'strong' && strong.children.length === 1 &&
    strong.children[0].type === 'text' && strong.children[0].value === label;
}

function element(name, props, children) {
  return {
    type: 'mdxJsxFlowElement', name,
    attributes: Object.entries(props).map(([name, value]) => ({
      type: 'mdxJsxAttribute', name, value,
    })),
    children,
  };
}

// Let the bundler track the example file just like any other imported source.
function sourceAttribute(url) {
  const request = url + '?handbook-source';
  return {
    type: 'mdxJsxAttributeValueExpression',
    value: 'require(' + JSON.stringify(request) + ')',
    data: { estree: {
      type: 'Program', sourceType: 'module',
      body: [{ type: 'ExpressionStatement', expression: {
        type: 'CallExpression', callee: { type: 'Identifier', name: 'require' },
        arguments: [{ type: 'Literal', value: request }], optional: false,
      } }],
    } },
  };
}

function wrapExamples(parent) {
  const nodes = parent.children;
  for (let i = 1; i < nodes.length; i++) {
    const code = nodes[i - 1];
    const paragraph = nodes[i];
    const [link] = paragraph.children ?? [];
    if (code.type !== 'code' || paragraph.type !== 'paragraph' || paragraph.children.length !== 1 ||
        link.type !== 'link' || link.children[0]?.value !== '전체 코드') continue;
    const handbook = /^\.\.\/\.\.\/examples\/handbook\/(?:src\/bin|python|web)\/([\w-]+)\.(rs|py|html|js)$/.exec(link.url);
    const projectFile = {
      '../../examples/room-booking/app.py': 'app.py',
      '../../examples/deskhand/src/main.rs': 'src/main.rs',
    }[link.url];
    if (!handbook && !projectFile) continue;
    const example = element('HandbookExample', {
      language: code.lang, filename: projectFile ?? (handbook[1] + '.' + handbook[2]),
      source: sourceAttribute(link.url), ...(projectFile ? { projectFile } : {}),
    }, [code]);
    nodes.splice(i - 1, 2, example);
  }
}

export default function sdkTabs() {
  return (tree) => {
    visit(tree, (node) => { if (node.children) wrapExamples(node); });
    const nodes = tree.children;
    for (let i = 0; i + 3 < nodes.length; i++) {
      const [rustLabel, rust, pythonLabel, python] = nodes.slice(i, i + 4);
      if (!isLabel(rustLabel, 'Rust') || !isLabel(pythonLabel, 'Python')) continue;
      const examples = rust.name === 'HandbookExample' && python.name === 'HandbookExample';
      const code = rust.type === 'code' && python.type === 'code' &&
        ((rust.lang === 'rust' && python.lang === 'python') || (rust.lang === 'sh' && python.lang === 'sh'));
      if (!examples && !code) continue;
      nodes.splice(i, 4, element('Tabs', { groupId: 'sdk-language' }, [
        element('TabItem', { value: 'rust', label: 'Rust' }, [rust]),
        element('TabItem', { value: 'python', label: 'Python' }, [python]),
      ]));
    }
  };
}
