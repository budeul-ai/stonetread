import React, {useState} from 'react';
import Link from '@docusaurus/Link';
import Tabs from '@theme/Tabs';
import TabItem from '@theme/TabItem';
import QuickstartTerminal from './QuickstartTerminal';
import transcripts from './quickstart-output.json';
import python from '../../../examples/handbook/python/shipping.py?home-code';
import rust from '../../../examples/handbook/src/bin/shipping.rs?home-code';
import styles from './shipping.module.css';

function shippingFee(amount, language) {
  const [, call, answer] = transcripts[amount][language].stdout.trim().split('\n');
  const [expression, result] = call.split(' → ');
  if (!answer || !result || !expression.includes(amount)) {
    throw new Error('Run pnpm -C docs capture:quickstart to refresh the shipping example');
  }
  return result;
}

function Copy({text, label}) {
  const [status, setStatus] = useState('');
  async function copy() {
    try {
      await navigator.clipboard.writeText(text);
      setStatus('Copied');
    } catch {
      setStatus('Copy failed');
    }
    setTimeout(() => setStatus(''), 1800);
  }
  return <button className={styles.copy} type="button" onClick={copy} aria-live="polite">
    <svg viewBox="0 0 20 20" width="16" height="16" fill="none" stroke="currentColor" strokeWidth="1.5" aria-hidden="true">
      <rect x="7" y="7" width="10" height="11" rx="2"/><path d="M4 13H3a1 1 0 0 1-1-1V3a1 1 0 0 1 1-1h9a1 1 0 0 1 1 1v1"/>
    </svg>{status || label}
  </button>;
}

const files = [
  {language: 'python', name: 'Python', path: 'python/shipping.py', lines: python},
  {language: 'rust', name: 'Rust', path: 'src/bin/shipping.rs', lines: rust},
];

function SourceFile({file, amount}) {
  const [expanded, setExpanded] = useState(false);
  const {language, path, lines} = file;
  const source = lines.map(line => line.map(([text]) => text).join(''));
  const start = source.findIndex(line => line.startsWith(language === 'python' ? '@tool' : '///'));
  const end = source.findIndex(line => line.trimStart().startsWith(
    language === 'python' ? 'agent = Agent(' : '.build()?;'
  ));
  if (start < 0 || end < start) throw new Error('Missing shipping example boundary in ' + path);
  const offset = expanded ? 0 : start;
  const toolEnd = source.findIndex(line => line.startsWith(language === 'python' ? 'async def main' : '#[tokio::main]'));
  const visible = expanded ? lines : lines.slice(start, end + 1);
  const command = transcripts[amount][language].command;
  const fee = JSON.stringify(shippingFee(amount, language));
  function tokenClass(text, line) {
    if (line < toolEnd && text === fee) return styles.chosen;
    if (/^(->|=>|>=|::)$/.test(text)) return styles.operator;
    return undefined;
  }
  return <div className={styles.panes}>
    <div className={styles.source}>
      <div className={styles.bar}>
        <span className={styles.path}>examples/handbook/{path}</span>
        <Copy text={source.join('\n') + '\n'} label="Copy file"/>
      </div>
      <pre className={styles.code} tabIndex={0} aria-label={path}><code>
        {visible.map((line, i) =>
          <span className={styles.line} key={offset + i} data-number={offset + i + 1}>
            <span>{line.map(([text, color], j) => <span key={j} style={{color}}
              className={tokenClass(text, offset + i)}>{text}</span>)}{'\n'}</span>
          </span>)}
      </code></pre>
      <button type="button" className={styles.expand} aria-expanded={expanded} onClick={()=>setExpanded(!expanded)}>
        <svg viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="currentColor" strokeWidth="1.5" aria-hidden="true"><path d="m3 6 5 5 5-5"/></svg>
        {expanded ? 'Show snippet' : 'Show full file · ' + lines.length + ' lines'}
      </button>
    </div>
    <aside className={styles.result}>
      <div className={styles.bar}><strong>Terminal</strong>
        <Copy text={'(cd examples/handbook && ' + command + ')'} label="Copy command"/>
      </div>
      <QuickstartTerminal key={amount} language={language} amount={amount}/>
      <p className={styles.note}><code>ScriptedProvider</code>가 모델 응답을 재현합니다. 배송비는 <code>shipping_fee</code>가 직접 계산하므로 API 키 없이 실행할 수 있습니다.</p>
      <p className={styles.hint}><Link to="/examples/quickstart#프로젝트-준비">실행 환경 준비</Link> 후 저장소 루트에서 복사한 명령을 실행하세요.</p>
    </aside>
  </div>;
}

export default function ShippingDemo() {
  const [amount, setAmount] = useState('32000');
  return <section id="quickstart" className={styles.demo} aria-labelledby="shipping-title">
    <div className={styles.demoHead}>
      <div>
        <h2 id="shipping-title">배송비 계산 도구 만들기</h2>
        <p>5만 원 이상 주문하면 배송비가 무료입니다. 금액을 바꿔 계산 결과를 확인하세요.</p>
      </div>
      <div className={styles.controls} role="group" aria-label="주문 금액">
        <span>주문 금액</span>
        {Object.keys(transcripts).map(value =>
          <button type="button" key={value} aria-pressed={amount === value}
            onClick={() => setAmount(value)}>
            {Number(value).toLocaleString('ko-KR')}원
          </button>)}
      </div>
    </div>
    <div className={styles.editor}>
      <Tabs groupId="sdk-language" defaultValue="python" lazy>
        {files.map(file => <TabItem key={file.language} value={file.language}
          label={file.path.split('/').pop()} attributes={{'aria-label': file.name}}>
          <SourceFile file={file} amount={amount}/>
        </TabItem>)}
      </Tabs>
    </div>
  </section>;
}
