// Moves real testnet USDC through a deployed lock contract and checks every balance.
// node scripts/live-testnet.mjs <lock id> [fast lock id]
// The fast one is the same code built with 5-second review and referee periods, so the
// deadline paths can run. SDK=<folder with @stellar/stellar-sdk in node_modules>.
import { randomBytes } from 'node:crypto';
import { createRequire } from 'node:module';
const { Asset, Horizon, Keypair, Networks, Operation, SorobanDataBuilder, TransactionBuilder, contract } = createRequire(`${process.env.SDK ?? process.cwd()}/package.json`)('@stellar/stellar-sdk');

const [LOCK, FAST] = process.argv.slice(2);
const H = new Horizon.Server('https://horizon-testnet.stellar.org');
const rpcUrl = 'https://soroban-testnet.stellar.org';
const networkPassphrase = Networks.TESTNET;
const USDC = new Asset('USDC', 'GBBD47IF6LWK7P7MDEVSCWR7DPUWV3NY3DTQEVFL4NAT4AQH3ZLLFLA5');
const ONE = 10_000_000n;
const sleep = (ms) => new Promise((ok) => setTimeout(ok, ms));
let failed = 0;
const check = (what, got, want) => { const ok = got === want; if (!ok) failed++; console.log(`${ok ? 'ok  ' : 'FAIL'} ${what}${ok ? '' : `: got ${got}, expected ${want}`}`); };

/** For setup only: testnet's faucet and exchange drop requests now and then. */
async function retry(what, fn) {
  for (let i = 1; ; i++) {
    try { return await fn(); } catch (err) { if (i === 5) throw err; console.log(`retrying ${what}: ${err.message}`); await sleep(3_000); }
  }
}
async function classic(k, ops) {
  const b = new TransactionBuilder(await H.loadAccount(k.publicKey()), { fee: '100000', networkPassphrase });
  ops.forEach((o) => b.addOperation(o));
  const tx = b.setTimeout(60).build(); tx.sign(k); await H.submitTransaction(tx);
}
const wallet = (usdc) => retry('wallet setup', async () => {
  const k = Keypair.random();
  const r = await fetch(`https://friendbot.stellar.org?addr=${k.publicKey()}`);
  if (!r.ok) throw new Error(`friendbot ${r.status}`);
  await classic(k, [Operation.changeTrust({ asset: USDC }), ...(usdc ? [Operation.pathPaymentStrictReceive({ sendAsset: Asset.native(), sendMax: '900', destination: k.publicKey(), destAsset: USDC, destAmount: usdc })] : [])]);
  return k;
});
const units = async (k) => BigInt((await retry('balance', () => H.loadAccount(k.publicKey()))).balances.find((b) => b.asset_code === 'USDC')?.balance.replace('.', '') ?? 0);
const as = (contractId, k) => contract.Client.from({ contractId, rpcUrl, networkPassphrase, publicKey: k.publicKey(), ...contract.basicNodeSigner(k, networkPassphrase) });
/**
 * When a share can't be delivered, the simulation leaves the contract's own balance entry
 * out of its write estimate, and the network then refuses the call. So allow for more.
 */
function withMargin(tx) {
  const data = new SorobanDataBuilder(tx.simulationData.transactionData);
  const { instructions, diskReadBytes, writeBytes } = data.build().resources;
  const resourceFee = data.build().resourceFee + 100_000n;
  data.setResources(Math.ceil(instructions * 1.1), diskReadBytes, writeBytes + 1_024).setResourceFee(resourceFee);
  // Signing rebuilds the transaction from this.
  Object.defineProperty(tx, 'simulationData', { value: { ...tx.simulationData, transactionData: data.build() } });
  return tx;
}
const run = async (p) => {
  const sent = await withMargin(await p).signAndSend();
  const reply = sent.getTransactionResponse;
  // The network's verdict. The return value is only read for the contract's own error.
  if (reply?.status !== 'SUCCESS') throw new Error(`${reply?.status ?? 'no reply'} ${sent.sendTransactionResponse?.hash}`);
};
const refused = async (p) => { try { const tx = await p; if (tx.result?.isErr?.()) return true; await tx.signAndSend(); return false; } catch { return true; } };

const [client, freelancer, referee] = await Promise.all([wallet('12'), wallet(), wallet()]);
async function open(id, review) {
  const c = { client: await as(id, client), freelancer: await as(id, freelancer), referee: await as(id, referee) };
  const terms = { id: randomBytes(16), freelancer: freelancer.publicKey(), referee: referee.publicKey(), amount: 2n * ONE, delivery_secs: 86_400n, review_secs: BigInt(review) };
  c.key = Buffer.from((await c.client.key({ terms })).result);
  await run(c.client.lock({ client: client.publicKey(), terms }));
  return c;
}

let c = await open(LOCK, 7 * 86400);
check('the client is charged when they lock', await units(client), 10n * ONE);
check('the freelancer has nothing yet', await units(freelancer), 0n);
check('the client cannot take it back early', await refused(c.client.reclaim({ key: c.key })), true);
await run(c.freelancer.deliver({ key: c.key }));
check('silence does not pay before the review ends', await refused(c.freelancer.claim({ key: c.key })), true);
await run(c.client.approve({ key: c.key }));
check('approval pays the freelancer', await units(freelancer), 2n * ONE);
check('it cannot be approved twice', await refused(c.client.approve({ key: c.key })), true);

c = await open(LOCK, 7 * 86400);
await run(c.freelancer.deliver({ key: c.key }));
await run(c.client.dispute({ key: c.key }));
await run(c.referee.resolve({ key: c.key, to_freelancer: ONE / 2n }));
check('the referee gives the freelancer 0.5', await units(freelancer), 25n * ONE / 10n);
check('and the client 1.5', await units(client), 95n * ONE / 10n);

if (FAST) {
  c = await open(FAST, 5);
  await run(c.freelancer.deliver({ key: c.key }));
  await sleep(12_000);
  await run(c.referee.claim({ key: c.key }));
  check('silence pays the freelancer, triggered by someone else', await units(freelancer), 45n * ONE / 10n);

  c = await open(FAST, 60);
  await run(c.freelancer.deliver({ key: c.key }));
  await run(c.client.dispute({ key: c.key }));
  // The freelancer can no longer receive USDC: a real removed trustline.
  await classic(freelancer, [Operation.payment({ destination: client.publicKey(), asset: USDC, amount: '4.5' }), Operation.changeTrust({ asset: USDC, limit: '0' })]);
  const before = await units(client);
  await sleep(6_000);
  await run(c.client.split({ key: c.key }));
  check('a silent referee: the client still gets their half', (await units(client)) - before, ONE);
  await classic(freelancer, [Operation.changeTrust({ asset: USDC })]);
  await run(c.client.withdraw({ key: c.key }));
  check('the freelancer collects theirs once they can receive it', await units(freelancer), ONE);

}

if (FAST) {
  c = await open(FAST, 60);
  const left = (await H.loadAccount(freelancer.publicKey())).balances.find((b) => b.asset_code === 'USDC').balance;
  await classic(freelancer, [...(Number(left) ? [Operation.payment({ destination: client.publicKey(), asset: USDC, amount: left })] : []), Operation.changeTrust({ asset: USDC, limit: '0' })]);
  await run(c.client.approve({ key: c.key }));
  check('only the freelancer can redirect their share', await refused(c.client.withdraw_to({ key: c.key, owner: client.publicKey(), to: client.publicKey() })), true);
  const had = await units(referee);
  await run(c.freelancer.withdraw_to({ key: c.key, owner: freelancer.publicKey(), to: referee.publicKey() }));
  check('a freelancer who can no longer receive sends it to another wallet', (await units(referee)) - had, 2n * ONE);
}
console.log(failed ? `${failed} FAILED` : 'PASS');
process.exit(failed ? 1 : 0);
