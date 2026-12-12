import React from 'react';
import CodeBlock from '@theme/CodeBlock';

export default function HandbookExample({ language, filename, source, projectFile, children }) {
  const name = filename.replace(/\.[^.]+$/, '');
  const features = name === 'app-toolset-responses' ? ' --features openai-responses' : '';
  const command = language === 'rust'
    ? 'cargo run --locked --manifest-path examples/handbook/Cargo.toml' + features + ' --bin ' + name
    : 'uv run --locked --project examples/handbook python examples/handbook/python/' + filename;
  return (
    <div className="handbook-example">
      <details open>
        <summary>핵심 로직</summary>
        {children}
      </details>
      <details>
        <summary>전체 코드 · {filename}</summary>
        {!projectFile && (language === 'rust' || language === 'python') && <>
          <p>저장소 루트에서 실행</p>
          <CodeBlock language="bash">{command}</CodeBlock>
        </>}
        <CodeBlock language={language} title={filename}>{source.trimEnd()}</CodeBlock>
      </details>
    </div>
  );
}
