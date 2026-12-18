# ErgoScan's oracle-core

**English** · [Русский](ERGOSCAN.ru.md)

This is the oracle-core we run as oracle operators. Branch `ergoscan` sits on top of upstream
[`ergoplatform/oracle-core`](https://github.com/ergoplatform/oracle-core) at `46a275c` (v2.0.1).
The contracts, the pool config format and the commands of upstream are unchanged.

**Why we publish it.** We think every operator has the right to win a refresh. The refresh race
is decided in milliseconds, and the code below is how we take part in it. It is open so that
anyone can do the same.

## Contents

- [The refresh at the block boundary](#the-refresh-at-the-block-boundary)
- [Fair-play rules](#fair-play-rules)
- [Getting the refresh into the mempool first](#getting-the-refresh-into-the-mempool-first)
- [Datapoints](#datapoints)
- [Smaller changes](#smaller-changes)
- [Running it](#running-it)
- [Where to look in the code](#where-to-look-in-the-code)

## The refresh at the block boundary

An epoch can be collected in block **L** = pool box height + epoch length + 1. Every operator
who wants to collect it sends a refresh that spends the same pool box. The first valid one the
miner of block L sees wins; the rest are double spends. To be first, a refresh has to reach the
mempools **right after block L−1**, before anyone else's.

**Upstream** checks the chain every 30 seconds. It refreshes when the node's height is already L,
so its refresh can only go into block L+1. By then the epoch has usually been collected.

**This branch:**

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/img/pipeline-en-dark.png">
  <img alt="Prepare and sign at tip L−2; see block L−1 from the node log or the header poll; check the prepared refresh against block L−1 and keep or rebuild it; send at once over P2P and REST to our node and over REST to its peers. Every valid price confirmed by block L−1 goes in; the fee is never raised." src="docs/img/pipeline-en-light.png" width="900">
</picture>

1. **Prepare at L−2.** While the tip is L−2, the refresh for block L is built and signed in
   advance ([`prepared_refresh.rs`](core/src/prepared_refresh.rs)). It uses the prices in the
   chain plus those in the mempool, because most of those land in block L−1. While the tip is
   L−2, a watch reads this pool's prices in the mempool every 300 ms. When a price arrives that
   the prepared refresh lacks, or one it took leaves the mempool, the refresh is prepared and
   signed again, so block L−1 more often confirms it as it is
   ([`mempool_oracle.rs`](core/src/mempool_oracle.rs)). The first signed refresh is kept next
   to the new one: a price that reaches the mempool late often misses block L−1, and then the
   earlier refresh is the one that matches.
2. **See block L−1 at once.** The tip comes from the node's own log line `New height`, the
   earliest clock there is ([`height_watch.rs`](core/src/height_watch.rs)). `/info` and a header
   poll are the backup. The main loop runs every 50 ms and wakes the moment the tip moves.
3. **Check against block L−1.** Before a single byte leaves, the prepared set is compared with
   the body of block L−1 (`realign_prepared` in [`main.rs`](core/src/main.rs)). The body is
   stored a few ms after the header, while the node still spends 100–500 ms applying it. If the
   block confirms the same prices as one of the two prepared refreshes, its signed bytes go out
   as they are. If not, the refresh is rebuilt from what the block shows and signed again.
4. **Outputs born at L−1.** The refresh outputs get creation height L−1, and the scripts are
   proved for height L (`BORN_ONE_BELOW_INCLUSION` in
   [`refresh.rs`](core/src/pool_commands/refresh.rs)). With creation height L, a node that has
   not finished block L−1 would reject the transaction outright.
5. **Send at once**, three ways in parallel, plus an optional fourth. See the next sections.
6. **A block without a refresh.** When block L brings no refresh, the epoch stays open and the
   race repeats at the next block. From L−1 on, the refresh for the block after the tip is also
   prepared and signed in advance (`PRESIGN_NEXT_WAVE` in [`main.rs`](core/src/main.rs)). Before,
   it was built only after the new tip, about half a second later. It waits until the body of the
   new block is read. If that block or an earlier one spent the pool box or the refresh box,
   nothing is sent. If the block's prices differ from the prepared set, the refresh is rebuilt
   from the chain. It leaves only with exactly the prices the chain holds.

## Fair-play rules

The check in step 3 exists so that **no operator's valid price is dropped** by our refresh. Each
rule is a constant with its history in the code.

- A refresh carries exactly the prices that are in the chain once block L−1 is applied. It never
  includes a price that is only in the mempool, the same rule the other main collectors follow.
- `KEEP_PREPARED_WHEN_BLOCK_ONLY_ADDS = false`. When block L−1 brings new prices of this epoch,
  we rebuild to include them, even though the smaller prepared refresh would race better. When we
  tried keeping it, our refreshes left out valid prices and their owners lost the reward.
- `TRIM_GUESS_TO_MIN_DATA_POINTS = false`. The prepared refresh is never cut down to the minimum
  number of prices to make it smaller.
- `SEND_GUESS_WHEN_CHAIN_SHORT = true`. Only when the chain alone has fewer prices than the
  minimum, so that nobody who builds from the chain can collect at this height, the prepared
  refresh with its mempool prices goes out. This applies to block L only: a refresh prepared
  for a later block of the same epoch (step 6) never carries a mempool price.
- **The refresh fee is never raised.** While our datapoint is still unconfirmed, no second one is
  built and its fee is not raised ([`inflight_price.rs`](core/src/inflight_price.rs)).

## Getting the refresh into the mempool first

While a node applies a new block, its REST API checks a transaction against the **previous**
state. For a refresh of an epoch that ends with this block, that means a script failure. A
transaction offered over P2P instead **waits in the node's queue** and is checked against the new
state.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/img/timeline-en-dark.png">
  <img alt="Block 1 927 225: the node applies the block until 190 ms; a refresh posted through REST at 52 ms is rejected, while one that came over P2P waited in the queue and was accepted first." src="docs/img/timeline-en-light.png" width="900">
</picture>

So the signed refresh goes out three ways at once
([`refresh_broadcast.rs`](core/src/node_interface/refresh_broadcast.rs),
[`p2p_push.rs`](core/src/p2p_push.rs)):

- **P2P to our own node**, through [oracle-p2p](https://github.com/kayolo-ergoscan/oracle-p2p),
  a small P2P client we wrote for this. It is switched on by the file `p2p-refresh.on` in the
  oracle's working directory. The job for it is encoded when the refresh is signed, so after the
  check it leaves first, from the same thread, before the REST posts.
- **REST to our own node.** The answers that only mean “the node is still on the old state”
  (script failure, creation height ahead) are retried with the same bytes a few ms later.
  Anything else is final.
- **REST to the node's peers.** The `restApiUrl`s from `/peers/connected` are kept warm by a
  background thread. Each peer gets the same bytes on its own thread, again every 25 ms while it
  is a block behind. A peer that failed its last two probes is skipped.
- **P2P to a mining pool's node** (optional, off by default). Our node relays a refresh only
  once it has applied block L−1 itself, and a pool's node may apply it sooner. A second
  oracle-p2p service holds one connection to such a node from a separate public address of the
  server, never the one our node uses, and gets the same job when the file `p2p-pool.on`
  exists. The job carries the header id of block L−1: the service asks the pool's node for that
  header and announces the refresh only once the node has it, because a node without that block
  would count the refresh as invalid and penalize the sender. The refresh is served once, and the
  job ends after 3 s. In our first measurement (29 Nov 2026) the pool's node had applied block
  L−1 about 50 ms before ours.
  Several pool nodes: simplest is one `oracle-p2p pools` service that holds all of them (a file
  with one line per node; one control port, so `p2p-pool.on` keeps the single line
  `127.0.0.1:9078`). The service hands the job to every node at the same moment and answers
  with the sum. One `serve` per node, each listed in `p2p-pool.on`, works too.

Nothing leaves before the check. After it, the same signed bytes go everywhere, so there is
one id everywhere, and repeated posts at the same tip never sign a new transaction.

## Datapoints

Getting the datapoint into the epoch is what gives an operator the right to collect it at all
([`state.rs`](core/src/state.rs)).

- A new datapoint is due from the middle of the epoch (`>=` instead of upstream's `>`). One
  block earlier, so it is mined inside the epoch more often.
- A datapoint posted into the wrong epoch is not republished at once. Upstream did that, and the
  new one often landed in the old epoch again. It waits for the middle of the new epoch.
- Right after a refresh the node's index can still show the old pool box. For one tick, while
  our collected box is above the pool box and the tip has not moved past it, no new datapoint is
  built.
- After a restart, the datapoint the previous run posted can still be in the mempool. Before
  building a new one, the oracle looks for a mempool price box of its own seat; if there is one,
  that tx counts as the datapoint in flight, and no second one is built.
- With `p2p-datapoint.on` in the working directory, the datapoint also goes to our node over P2P
  first. REST follows as before, and the answer “already in the mempool” counts as success.
- While the pool stands (too few prices agree, so every pass ends in a refresh try that comes out
  short), the price was not read again and the next datapoint went out with an hours-old one.
  Now, once the race blocks L and L+1 are past and this block's try came out short, the exchange
  price is read once per block, after the try, so it never delays a refresh
  ([`main.rs`](core/src/main.rs), `pool_stands` in [`state.rs`](core/src/state.rs)).

## Smaller changes

- `split-wallet` command: puts pure ERG outputs in front and keeps tokens on their own boxes. It
  refuses to touch oracle-seat NFTs
  ([`split_wallet.rs`](core/src/cli_commands/split_wallet.rs)).
- `vendor/ergo-node-interface`: a copy of the crate's 0.5.0 (MIT). Two changes: node calls time
  out after 1 s to connect and 2 s in total, so a stuck call cannot hide the next block; and one
  HTTP client is built once and reused. Building a client costs 10–30 ms, a call on a reused one
  about 1 ms. With it, the check against block L−1 has the block body about 25 ms after the
  header instead of about 60 ms (measured 29 Nov 2026).
- `rust-toolchain`: 1.88.0, the toolchain we build and run with.

## Running it

```sh
cargo build --release --locked -p oracle-core
```

`--locked` builds with the exact dependency versions in `Cargo.lock`, the ones our oracle runs.

Configure and run the oracle as upstream describes in [README.md](README.md). Then the optional
parts:

```ini
# systemd drop-in for the oracle unit; the node's log gives the earliest tip
[Service]
Environment=ORACLE_NODE_LOG=/home/ergo/.ergo/ergo.log
```

```sh
# P2P: run oracle-p2p next to the node, then switch it on per pool (working directory):
oracle-p2p serve --peer 127.0.0.1:9030 --control 127.0.0.1:9077 --arm --quiet
touch p2p-datapoint.on p2p-refresh.on      # rm to switch off; no restart needed
```

```sh
# optional: a mining pool's node, from a second public address of the server
oracle-p2p serve --peer <pool node>:9030 --allow-remote --bind <second address> \
  --control 127.0.0.1:9078 --require-have-header --quiet      # add --arm after a dry run
echo 127.0.0.1:9078 > p2p-pool.on                # one line per service
# a node that checks a transaction at once, without the reference node's filter
# (see oracle-p2p README): add --header-inv-trigger --keepalive-header
# several nodes in one process (see oracle-p2p README, "pools"):
#   oracle-p2p pools --nodes nodes.conf --allow-remote --bind <second address> --control 127.0.0.1:9078 --quiet
```

Without `ORACLE_NODE_LOG` the tip comes from `/info` and the header poll alone. Without the flag
files and the service, everything goes through REST as before.

## Where to look in the code

| File | What is in it |
|---|---|
| [`core/src/height_watch.rs`](core/src/height_watch.rs) | The tip: node log line, `/info`, header poll |
| [`core/src/prepared_refresh.rs`](core/src/prepared_refresh.rs) | Refresh prepared and signed at L−2, what block L−1 keeps of it |
| [`core/src/main.rs`](core/src/main.rs) | The loop, the early submit, `realign_prepared` and the fair-play constants |
| [`core/src/pool_commands/refresh.rs`](core/src/pool_commands/refresh.rs) | Which prices a refresh may use, outputs born at L−1 |
| [`core/src/node_interface/refresh_broadcast.rs`](core/src/node_interface/refresh_broadcast.rs) | REST to our node and to its peers, retries, warm peer list |
| [`core/src/p2p_push.rs`](core/src/p2p_push.rs) | Hand-off to oracle-p2p, flag files, the copy for a pool's node |
| [`core/src/state.rs`](core/src/state.rs) | When a datapoint or a refresh is due |
| [`core/src/inflight_price.rs`](core/src/inflight_price.rs) | One datapoint in flight, no fee bumps |
| [`core/src/mempool_oracle.rs`](core/src/mempool_oracle.rs) | Pool prices in the mempool: the L−2 watch, our own price after a restart |

Comments in the code keep the dated history of each rule: which block showed the problem, and
what changed.

License: Apache-2.0, as upstream ([LICENSE](LICENSE)). Changes by [ErgoScan](https://ergoscan.me).
