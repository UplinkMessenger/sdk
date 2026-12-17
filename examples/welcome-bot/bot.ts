import { welcome } from './welcome.ts';

if (!process.env.UPLINK_SPACE) throw Error('Set UPLINK_SPACE to your public space link.');
const stop = await welcome(process.env.UPLINK_SPACE, process.env.UPLINK_HUB);
console.log('Connected. Join from another browser and type !rules.');
process.once('SIGINT', stop);
process.once('SIGTERM', stop);
