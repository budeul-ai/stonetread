// Run only the two fixed, API-key-free handbook programs, in the same directory
// shown in the terminal. Static sites ship a captured copy of their stdout.
import {execFile} from 'node:child_process';
import {writeFile} from 'node:fs/promises';
import {fileURLToPath, pathToFileURL} from 'node:url';
import {promisify} from 'node:util';

const execute = promisify(execFile);
const handbook = fileURLToPath(new URL('../../examples/handbook/', import.meta.url));
const target = fileURLToPath(new URL('../../target/', import.meta.url));
const programs = new Map([
  ['python', ['uv', 'run', '--locked', 'python', 'python/quickstart-stream.py']],
  ['rust', ['cargo', 'run', '--quiet', '--locked', '--bin', 'quickstart-stream']],
]);
const pending = new Map();

async function run(language, onOutput) {
  const [program, ...args] = programs.get(language);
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
        server.app.post(baseUrl + '__quickstart/:language', async (request, response) => {
          const language = request.params.language;
          if (!programs.has(language)) return response.sendStatus(404);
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
          let job = pending.get(language);
          if (!job) {
            job = {stdout: '', listeners: new Set()};
            pending.set(language, job);
            job.done = run(language, stdout => {
              job.stdout += stdout;
              for (const listener of job.listeners) listener({stdout});
            }).finally(() => pending.delete(language));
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
  const entries = await Promise.all([...programs.keys()].map(async language => [language, await run(language)]));
  const output = new URL('../src/landing/quickstart-output.json', import.meta.url);
  await writeFile(output, JSON.stringify(Object.fromEntries(entries), null, 2) + '\n');
}

if (process.argv[1] && pathToFileURL(process.argv[1]).href === import.meta.url) {
  capture().catch(error => {
    console.error(error.message);
    process.exitCode = 1;
  });
}
