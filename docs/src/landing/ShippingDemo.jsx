import React, {useState} from 'react';
import Link from '@docusaurus/Link';
import Tabs from '@theme/Tabs';
import TabItem from '@theme/TabItem';
import QuickstartTerminal from './QuickstartTerminal';
import transcripts from './quickstart-output.json';
import python from '../../../examples/handbook/python/shipping.py?home-code';
import rust from '../../../examples/handbook/src/bin/shipping.rs?home-code';
import styles from './shipping.module.css';

function Actor({name, children}) {
  return <div className={styles.actor}>
    <svg viewBox="0 0 72 64" fill="none" stroke="#173f39" strokeWidth="1.7"
      strokeLinejoin="round" strokeLinecap="round" aria-hidden="true">
      {children}
    </svg>
    {name}
  </div>;
}

function shippingTrace(amount) {
  const [question, call, answer] = transcripts[amount].python.stdout.trim().split('\n');
  const [expression, result] = call.split(' → ');
  if (!answer || !result || !expression.includes(amount)) {
    throw new Error('Run pnpm -C docs capture:quickstart to refresh the shipping example');
  }
  return {question, expression, result, answer};
}

function Sequence({amount}) {
  const {question, expression, result, answer} = shippingTrace(amount);
  return <div className={styles.sequence}>
    <div className={styles.actors}>
      <Actor name="사용자">
        <path d="M11 52V20a6 6 0 0 1 6-6h38a6 6 0 0 1 6 6v25a6 6 0 0 1-6 6H28L15 60v-9Z" fill="#7495d0"/>
        <path d="M10 51V15a6 6 0 0 1 6-6h38a6 6 0 0 1 6 6v24a6 6 0 0 1-6 6H27L13 55Q10 57 10 51Z" fill="#c0dafe"/>
        {[23,35,47].map(x => <circle key={x} cx={x} cy="27" r="2" fill="#194067"/>)}
      </Actor>
      <Actor name="에이전트">
        {[28,14,0].map((y,i) => <g transform={'translate(0 '+y+')'} key={y}>
          <path d="M7 16v6l29 13 29-13v-6" fill="#3f9e81"/>
          <path d="M36 29v6l29-13v-6Z" fill="#25836b"/>
          <path d="M7 16 36 3l29 13-29 13Z" fill={i===2?'#acf1c9':'#63cd9c'}/>
        </g>)}
        <path d="m36 9 3 5 10 2-10 2-3 5-3-5-10-2 10-2Z" fill="#175844" stroke="none"/>
      </Actor>
      <Actor name="배송비 도구">
        <path d="M10 17 36 5l26 12v30L36 60 10 47Z" fill="#f9c078"/>
        <path d="m36 30 26-13v30L36 60Z" fill="#e79b5d"/>
        <path d="M10 17 36 5l26 12-26 13Z" fill="#ffdfac"/>
        <path d="m31 28 26-13-10-5-26 13v11l10 5Z" fill="#fff4db"/>
        <path d="m43 46 12-6m-12 10 8-4"/>
      </Actor>
    </div>
    <ol className={styles.arrows} aria-live="polite">
      {[question, expression, result, answer].map((label, i) =>
        <li key={i} style={{'--delay': (i * 1.15) + 's'}}>
          <span className={styles.sr}>{['사용자 질문', '에이전트의 도구 호출', '도구 반환값', '에이전트 답변'][i]}</span>
          {label}<i aria-hidden="true"/>
        </li>)}
    </ol>
  </div>;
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
  const fee = JSON.stringify(shippingTrace(amount).result);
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

export default function ShippingDemo({children}) {
  const [amount, setAmount] = useState('32000');
  const [play, setPlay] = useState(0);
  return <>
    <div className={styles.hero}>
      {children}
      <figure className={styles.flow} aria-label="배송비를 묻고 답하는 과정">
        <Sequence key={play} amount={amount}/>
        <figcaption className={styles.controls}>
          <span>주문 금액</span>
          {Object.keys(transcripts).map(value =>
            <button type="button" key={value} aria-pressed={amount===value}
              onClick={() => {setAmount(value); setPlay(play+1);}}>
              {Number(value).toLocaleString('ko-KR')}원
            </button>)}
          <button className={styles.replay} type="button" onClick={()=>setPlay(play+1)} aria-label="다시 재생">
            <svg viewBox="0 0 20 20" width="17" height="17" fill="none" stroke="currentColor" strokeWidth="1.7" strokeLinecap="round" aria-hidden="true">
              <path d="M4 7a7 7 0 1 1 0 6M4 2v5h5"/>
            </svg><span>다시 재생</span>
          </button>
        </figcaption>
      </figure>
    </div>
    <section id="quickstart" className={styles.editor} aria-label="배송비 도구 예제">
      <Tabs groupId="sdk-language" defaultValue="python" lazy>
        {files.map(file => <TabItem key={file.language} value={file.language}
          label={file.path.split('/').pop()} attributes={{'aria-label': file.name}}>
          <SourceFile file={file} amount={amount}/>
        </TabItem>)}
      </Tabs>
    </section>
  </>;
}
