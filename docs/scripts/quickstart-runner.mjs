// Run only the two fixed, API-key-free handbook programs, in the same directory
// shown in the terminal. Static sites ship a captured copy of their stdout.
import assert from 'node:assert/strict';
import {execFile} from 'node:child_process';
import {writeFile} from 'node:fs/promises';
import {fileURLToPath, pathToFileURL} from 'node:url';
import {promisify} from 'node:util';

const execute = promisify(execFile);
const handbook = fileURLToPath(new URL('../../examples/handbook/', import.meta.url));
const target = fileURLToPath(new URL('../../target/', import.meta.url));
const programs = new Map([
  ['python', ['uv', 'run', '--locked', 'python', 'python/shipping.py']],
  ['rust', ['cargo', 'run', '--quiet', '--locked', '--bin', 'shipping', '--']],
]);
const amounts = ['32000', '50000'];
const pending = new Map();

async function run(language, amount, onOutput) {
  const [program, ...args] = [...programs.get(language), amount];
  const execution = execute(program, args, {
    cwd: handbook, encoding: 'utf8', timeout: 180_000, maxBuffer: 64 * 1024,
    env: {...process.env, CARGO_TARGET_DIR: process.env.CARGO_TARGET_DIR || target, PYTHONUNBUFFERED: '1'},
  });
  if (onOutput) execution.child.stdout.setEncoding('utf8').on('data', onOutput);
  const {stdout} = await execution;
  return {command: [program, ...args].join(' '), stdout};
}

export default function quickstartPlugin({baseUrl}) {
  return {
    name: 'handbook-quickstart-terminal',
    configureWebpack() {
      // "start" has a loopback HTTP server. Production is a plain static site.
      if (process.env.NODE_ENV !== 'development') return {};
      return {devServer: {onListening(server) {
        server.app.post(baseUrl + '__quickstart/:language/:amount', async (request, response) => {
          const {language, amount} = request.params;
          if (!programs.has(language) || !amounts.includes(amount)) return response.sendStatus(404);
          if (!request.socket.localAddress?.match(/^(127\.0\.0\.1|::1|::ffff:127\.0\.0\.1)$/)
            || request.get('Sec-Fetch-Site') === 'cross-site'
            || (request.get('Origin') && request.get('Origin') !== request.protocol + '://' + request.get('Host'))) {
            return response.sendStatus(403);
          }
          response.type('application/x-ndjson').set('Cache-Control', 'no-store, no-transform');
          response.flushHeaders();
          function send(event) {
            response.write(JSON.stringify(event) + '\n');
            response.flush?.();
          }
          const key = language + amount;
          let job = pending.get(key);
          if (!job) {
            job = {stdout: '', listeners: new Set()};
            pending.set(key, job);
            job.done = run(language, amount, stdout => {
              job.stdout += stdout;
              for (const listener of job.listeners) listener({stdout});
            }).finally(() => pending.delete(key));
          }
          if (job.stdout) send({stdout: job.stdout});
          job.listeners.add(send);
          response.on('close', () => job.listeners.delete(send));
          try {
            await job.done;
            if (!response.destroyed) send({exitCode: 0});
          } catch (error) {
            console.error('Quickstart (' + language + ') failed:', error.message);
            if (!response.destroyed) send({error: 'Quickstart execution failed'});
          } finally {
            job.listeners.delete(send);
            response.end();
          }
        });
      }}};
    },
  };
}

async function capture() {
  const entries = {};
  for (const amount of amounts) {
    const python = await run('python', amount);
    const rust = await run('rust', amount);
    assert.equal(python.stdout, rust.stdout);
    entries[amount] = {python, rust};
  }
  const output = new URL('../src/landing/quickstart-output.json', import.meta.url);
  await writeFile(output, JSON.stringify(entries, null, 2) + '\n');
}

if (process.argv[1] && pathToFileURL(process.argv[1]).href === import.meta.url) {
  capture().catch(error => {
    console.error(error.message);
    process.exitCode = 1;
  });
}
