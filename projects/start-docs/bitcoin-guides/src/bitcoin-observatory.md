# Bitcoin Observatory

Bitcoin Observatory shows your own Bitcoin node at work: a live dashboard of its sync, peers, traffic, mempool and newest blocks, around a 3D picture of the network it knows and the whole chain it holds. It only reads the node. It cannot change its settings, spend from its wallets or send anything through it.

![Bitcoin Observatory: the dashboard around the picture of the network and the chain](assets/bitcoin-observatory/whole-picture.jpg)

## Setting it up

1. Install **Bitcoin Observatory** from the Marketplace. Your Bitcoin node does not need to finish syncing first.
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

When a block arrives, you see it land on top of the chain as the mempool empties into it.

## Looking closer

Point at any part of the picture and it lights up and names itself. Click it, or its button above the picture, to look at that part alone: a network, a halving era or the mempool. The panel beside it then shows its figures.

![The Tor network in focus, with its figures beside it](assets/bitcoin-observatory/tor-sector.jpg)

Inside a part, click a peer, an address or a block to see everything your node knows about it. Close the panel to return to where you were.

The search box finds a block by height or hash, a transaction by id, and a peer or known address by any part of its address.

## Looking up Bitcoin addresses

The search box can also show the balance and history of any Bitcoin address. A Bitcoin node keeps no index of addresses, so this needs an [Electrum server](electrum-servers.md) on the same server, and it is off until you turn it on:

1. Run Bitcoin Observatory's **Enable Address Lookup** action. Fulcrum becomes a dependency.
2. If Fulcrum is not installed, install it and wait for its **Sync Progress** health check to finish. The rest of Bitcoin Observatory works meanwhile.
3. Type or paste an address into the search box.

The addresses you look up go only to your own Fulcrum.

## Making it public

Run the **Enable Public Access** action and the page no longer asks for a password: anyone who can reach its web interface sees exactly what you see, including the addresses your node advertises and its peers. StartOS still decides where the interface can be reached, so it becomes public to the internet only if you give it a public address. Each visitor is limited in how many lookups they can make, to keep a crowd from loading your node. **Disable Public Access** brings the password back.

## On a pruned node

Everything works on a [pruned node](archival-vs-pruned.md) except what the node no longer has. Details of a block stop at the blocks it still holds, and a confirmed transaction can be found by its id only on a node that keeps a transaction index, which a pruned node does not.
