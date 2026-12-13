import React, {useEffect, useState} from 'react';
import useBaseUrl from '@docusaurus/useBaseUrl';
import transcripts from './quickstart-output.json';
import styles from './shipping.module.css';

async function streamOutput(endpoint, signal, append) {
  const response = await fetch(endpoint, {method: 'POST', signal});
  if (!response.ok || !response.headers.get('content-type')?.startsWith('application/x-ndjson')) {
    throw new Error('Quickstart runner unavailable');
  }
  const reader = response.body.getReader();
  const decoder = new TextDecoder();
  let pending = '';
  let completed = false;
  try {
    while (true) {
      const {done, value} = await reader.read();
      pending += decoder.decode(value, {stream: !done});
      const lines = pending.split('\n');
      pending = lines.pop();
      for (const line of lines) {
        const event = JSON.parse(line);
        if (event.error) throw new Error(event.error);
        if (typeof event.stdout === 'string') append(event.stdout);
        if (event.exitCode === 0) completed = true;
      }
      if (done) break;
    }
    if (pending || !completed) throw new Error('Incomplete quickstart output');
  } finally {
    reader.releaseLock();
  }
}

const labels = {
  running: 'Running…', complete: 'Completed', captured: 'Sample output',
  unavailable: 'Run failed · Showing saved output',
};

export default function QuickstartTerminal({language, amount}) {
  const saved = transcripts[amount][language];
  const live = process.env.NODE_ENV === 'development';
  const endpoint = useBaseUrl('/__quickstart/' + language + '/' + amount);
  const [result, setResult] = useState(() => live
    ? {status: 'running', stdout: ''} : {status: 'captured', stdout: saved.stdout});

  useEffect(() => {
    if (!live) return;
    const controller = new AbortController();
    setResult({status: 'running', stdout: ''});
    streamOutput(endpoint, controller.signal, chunk => {
      if (!controller.signal.aborted) setResult(prev => ({...prev, stdout: prev.stdout + chunk}));
    }).then(() => {
      if (!controller.signal.aborted) setResult(prev => ({...prev, status: 'complete'}));
    }).catch(() => {
      if (!controller.signal.aborted) setResult({status: 'unavailable', stdout: saved.stdout});
    });
    return () => controller.abort();
  }, [endpoint, live, saved]);

  const text = result.stdout.replace(/^(?:\r?\n)+|(?:\r?\n)+$/g, '');
  const lines = text ? text.split(/\r?\n/) : [];
  return <div className={styles.terminal} role="group" aria-label={language + ' Terminal'} data-status={result.status}>
    <div className={styles.terminalBar}><span>examples/handbook/</span><span role="status">{labels[result.status]}</span></div>
    <div className={styles.command}><span aria-hidden="true">$</span> <code>{saved.command}</code></div>
    <div className={styles.consoleOutput} aria-label="Standard output" aria-busy={result.status === 'running'}>
      {lines.map((line, index) => <samp key={index} className={index === 1 ? styles.consoleEvent : undefined}
        style={{'--line-delay': result.status === 'captured' ? (index + 1) * 160 + 'ms' : '0ms'}}>{line}</samp>)}
    </div>
  </div>;
}
