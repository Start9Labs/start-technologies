# Start9 Bitcoin UI

Start9 Bitcoin UI shows your own Bitcoin node at work: a live dashboard of its sync, peers, traffic, mempool and newest blocks, around a 3D picture of the network it knows and the whole chain it holds. It only reads the node. It cannot change its settings, spend from its wallets or send anything through it.

![Start9 Bitcoin UI: the dashboard around the picture of the network and the chain](assets/start9-bitcoin-ui/whole-picture.jpg)

## Setting it up

1. On StartOS 0.4.3 or later, install **Start9 Bitcoin UI** from the Marketplace. It uses the **Bitcoin** service on the same server. Start or update Bitcoin if prompted; it does not need to finish syncing first.
2. Run its **Set Password** action and save the password it shows you. It cannot be shown again; running the action again replaces it.
3. Start the service and wait for its **Bitcoin Connection** health check to report that it is connected.
4. Open its **Web Interface** and enter the password.

The first time it connects, it reads the history of the chain from your node, so the chain in the picture fills in gradually.

## Reading the picture

Everything in the picture is your node's own view of Bitcoin.

- **The node** is the bright point at the centre, and the cloud around it is its **mempool**: the transactions waiting for a block.
- **The sky** around it is every address your node knows of, coloured by network. IPv4 addresses lie on the disc, each placed by its position in the IPv4 address space, so the large empty wedge is a range no node can use. The addresses on IPv6, Tor, I2P and CJDNS form the arcs beyond it.
- **Peers** are the bright stars joined to the node by beams: the nodes yours is connected to right now.
- **The chain** hangs beneath the node, every block since the first. Each turn is one difficulty period of 2,016 blocks, and the cone widens as mining difficulty has grown. Colour is the halving era, from 50 BTC a block at the bottom to today's at the top. A block sits further out the longer it took to find, and a blue spur marks a stale block: one that lost the race for its height.

When a block arrives, you see it land on top of the chain and the transactions it confirms leave the mempool.

## Looking closer

Point at any part of the picture and it lights up and names itself. Click it, or its button above the picture, to look at that part alone: a network, a halving era or the mempool. The panel beside it then shows its figures.

![The Tor network in focus, with its figures beside it](assets/start9-bitcoin-ui/tor-sector.jpg)

Inside a part, click a peer, an address or a block to see everything your node knows about it. Close the panel to return to where you were.

The search box finds a block by height or hash, a transaction by ID, and peers or known network addresses by a fragment of at least three characters.

## Looking up Bitcoin addresses

The search box can also show the balance and history of a Bitcoin address. Address lookup uses [Fulcrum](electrum-servers.md) on the same server, which requires an [archival Bitcoin node](archival-vs-pruned.md#what-on-demand-fetching-does-not-cover). Address lookup is off until you enable it:

1. Run Start9 Bitcoin UI's **Enable Address Lookup** action. Fulcrum becomes a dependency.
2. Install Fulcrum if needed, then make sure it is running and its **Sync Progress** health check reports that it is synced. The rest of Start9 Bitcoin UI works meanwhile.
3. Type or paste an address into the search box.

The addresses you look up go only to your own Fulcrum.

## Making it public

Run **Enable Public Access** to let anyone who can already reach the web interface see the dashboard without a password, including your node's advertised addresses and its peers' addresses. The action does not change where the interface is reachable. Each visitor's lookups are rate-limited. **Disable Public Access** restores the password requirement. If you skipped **Set Password**, the service cannot start until you set one.

## On a pruned node

The dashboard and chain picture work on a [pruned node](archival-vs-pruned.md). You can still look up old block headers by height or hash, but block contents and statistics are available only for blocks the node still holds. On a pruned node, transaction searches by ID are limited to the mempool, and Fulcrum address lookup requires switching to an archival node.
