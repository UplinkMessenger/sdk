/** Run after npm run build. The API token must stay on this device.
 * Without --review this example only validates and quotes. */
import { UsernameRegistrations } from '../dist/index.js';
import { setTimeout as wait } from 'node:timers/promises';

const args = process.argv.slice(2);
const review = args[0] === '--review';
if (review) args.shift();
if (!args.length) throw new Error('Provide one to 32 usernames as arguments.');
if (!process.env.UPLINK_API_TOKEN) throw new Error('Set UPLINK_API_TOKEN privately in this process.');
const client = new UsernameRegistrations(process.env.UPLINK_API_TOKEN, Number(process.env.UPLINK_API_PORT ?? 8765));
const plan = await client.prepare(args);
console.log(plan.names, plan.duplicates, 'duplicates removed,', plan.totalWei.toString(), 'wei plus gas');
if (review) {
  let job = await client.register(plan.names);
  console.log('Open Uplink to check the list and approve individual registrations.');
  for (;;) {
    console.table(job.states);
    if (job.closed) break;
    await wait(5000);
    job = await client.progress(job.ticket);
  }
  if (Object.values(job.states).some(status => status !== 'registered')) {
    console.log('Check the Wallet for unfinished or pending names before retrying.');
    process.exitCode = 2;
  }
}
