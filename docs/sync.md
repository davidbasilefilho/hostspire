# Sharing between machines

Several computers can keep their history in one Git repository that you own. It is off until you set it up.

## Set it up

`hostspire setup` asks about sharing among its questions, and `hostspire sync setup` does only this part. On the first machine, let hostspire make a private repository with the [GitHub CLI](https://cli.github.com), or give it the address of an empty one:

```sh
hostspire sync setup --create hostspire-data
hostspire sync setup https://github.com/example/hostspire-data
```

On a terminal, `hostspire sync setup` without an address asks which of the two you want. On the others, give the same address. `--create` never makes a public repository. Git uses the credentials it already has, and hostspire never asks for or stores any.

The address is `https://host/path`, `ssh://` or `user@host:path`. A repository that holds something else is refused.

## See what would leave

```sh
hostspire sync preview
```

It prints exactly the files that the next synchronisation would publish, and sends nothing. It follows the configuration file as it is now, while the service keeps the settings it started with: after a change, run `hostspire service restart`. The preview says when that is due.

| Leaves the machine | Stays, unless you turn it on |
|---|---|
| The average, the peak and the low of the readings in each minute | Readings of single programs outside sessions (`include_processes`) |
| Sessions, with the names of the programs and the curve of each reading | Names of the projects you build (`include_projects`) |
| Events and inventories | |

Raw readings never leave. Files are plain JSON, so anyone who can read the repository can read them: keep it private.

## How it works

Every machine has its own branch, `machines/<id>`, and writes to no other. There is nothing to merge, and two machines can never conflict. Once an hour is published its file never changes, and data that arrives late goes to a new file.

The service synchronises every 15 minutes. Being offline is normal: it goes on when the network is back. `hostspire sync now` does it at once, and `hostspire sync status` shows how far it got.

On the Git host, choose the branch of a machine to read its files.

## Read another machine

Nothing is downloaded until you ask:

```sh
hostspire sync machines
hostspire sync pull --all
hostspire sessions --machine <id>
```

`pull` brings the current files without their history and keeps them compressed. `sessions`, `events` and `report` then take `--machine`. On a terminal, `pull` without a machine and `--machine` without an id show the machines of the repository and ask which one; in a script they end with code 2.

## Names

A machine shows as a generated name until you give it one, in the `machine_name` key of the [configuration](usage.md#configuration). Its host name is never used.

## Stop

Answer no to sharing in `hostspire setup`, or empty the `remote` key of the configuration, and restart the service with `hostspire service restart` unless setup installed it again. What was published stays in the repository until you delete the branch or the repository.
