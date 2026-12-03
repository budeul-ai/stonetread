import React, {useEffect, useRef} from 'react';
import {diagramLayout, modules} from './runtime-flow';
import styles from './home.module.css';

const glyphs = {
  app: <><rect x="1" y="3" width="20" height="15" rx="2"/><path d="M1 8h20m-16 4 2 2-2 2m5 0h4"/></>,
  engine: <><rect x="4" y="4" width="14" height="14" rx="2"/><rect x="8" y="8" width="6" height="6"/><path d="M8 1v3m6-3v3M8 18v3m6-3v3M1 8h3m-3 6h3m14-6h3m-3 6h3"/></>,
  model: <><path d="m4 14 6-10 8 8-7 7Zm6-10 1 15m-7-5 14-2"/><circle cx="4" cy="14" r="2"/><circle cx="10" cy="4" r="2"/><circle cx="18" cy="12" r="2"/><circle cx="11" cy="19" r="2"/></>,
  store: <><ellipse cx="11" cy="5" rx="9" ry="3.5"/><path d="M2 5v12c0 5 18 5 18 0V5M2 11c0 5 18 5 18 0"/></>,
  tool: <><path d="m6 6-5 5 5 5m10-10 5 5-5 5m-4-13-3 16"/></>,
};

function Schematic({step, compact}) {
  const {width, height, nodes, wires} = diagramLayout(compact);
  const id = compact ? 'stone-narrow' : 'stone-wide';
  return <svg className={compact ? styles.narrowDiagram : styles.wideDiagram} viewBox={'0 0 ' + width + ' ' + height}
    role="img" aria-labelledby={id + '-title ' + id + '-desc'}>
    <title id={id + '-title'}>Runtime 호출 관계 · {step.name}</title>
    <desc id={id + '-desc'}>{step.heading} {Object.entries(step.wires).map(([port, [direction, label]]) => {
      const node = modules[port].name;
      return (direction === 'in' ? node + ' → Runtime' : 'Runtime ' + (direction === 'both' ? '↔ ' : '→ ') + node) + ', ' + label;
    }).join('. ')}</desc>
    <defs><marker id={id + '-active'}
      viewBox="0 0 10 10" refX="8" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse">
      <path d="M1 1 9 5 1 9z" fill="#c3ea94"/>
    </marker></defs>
    {Object.entries(wires).map(([key, wire]) => {
      const route = step.wires[key];
      const direction = route?.[0];
      const marker = 'url(#' + id + '-active)';
      return <g key={key} className={styles.route} data-active={!!route} data-route={key} data-direction={direction}>
        <polyline points={wire.points.map(p => p.join(',')).join(' ')} fill="none"
          markerStart={direction === 'in' || direction === 'both' ? marker : undefined}
          markerEnd={direction === 'out' || direction === 'both' ? marker : undefined}/>
        {route && <text x={wire.labelX} y={wire.labelY} textAnchor="middle">{route[1]}</text>}
      </g>;
    })}
    {Object.entries(nodes).map(([key, node]) => {
      const active = key === 'engine' || !!step.wires[key];
      const status = step.status[key];
      const textY = node.h / 2 - (status ? 12 : 2);
      const detailX = compact ? 11 : 49;
      const left = node.x - node.w / 2, top = node.y - node.h / 2;
      return <g key={key} transform={'translate(' + left + ' ' + top + ')'} className={styles.module}
        data-module={key} data-active={active} data-core={key === 'engine'}>
        <rect className={styles.plateSide} x="2" y="5" width={node.w} height={node.h} rx="7"/>
        <rect className={styles.plate} width={node.w} height={node.h} rx="7"/>
        <g transform={'translate(' + (compact ? 10 : 16) + ' ' + (compact ? textY - 14 : node.h / 2 - 11) + ')'} className={styles.glyph}>
          {glyphs[key]}
        </g>
        <text className={styles.nodeName} x={compact ? 39 : 49} y={textY}>{modules[key].name}</text>
        <text className={styles.nodeDetail} x={detailX} y={textY + 18}>{modules[key].detail}</text>
        {status && <text className={styles.nodeStatus} x={detailX} y={textY + 36}>{status}</text>}
      </g>;
    })}
  </svg>;
}

export default function RuntimeDiagram({step}) {
  const mount = useRef(null);
  const renderer = useRef(null);
  const current = useRef(step);
  useEffect(() => {
    current.current = step;
    renderer.current?.update(step);
  }, [step]);
  useEffect(() => {
    let cancelled = false;
    const host = mount.current;
    import('./flow-renderer').then(({createRenderer}) => {
      if (!cancelled) renderer.current = createRenderer(host, current.current);
    }).catch(() => { /* The server-rendered schematic also works without WebGL. */ });
    return () => {
      cancelled = true;
      renderer.current?.dispose();
      renderer.current = null;
    };
  }, []);
  return <figure className={styles.diagram}>
    <figcaption><strong>런타임 호출 관계</strong><span>{step.name}</span></figcaption>
    <div ref={mount} className={styles.graphic}>
      <Schematic step={step} compact={false}/><Schematic step={step} compact/>
    </div>
  </figure>;
}
