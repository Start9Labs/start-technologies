# Run Multiple Containers

Complex services often need multiple processes — an application server plus a database, a web frontend plus a backend API, or an app plus a cache layer. Each container gets its own subcontainer, daemon definition, health check, and dependency chain.

## Solution

Create multiple `SubContainer` instances in `setupMain()` — one per image (e.g., app, database, cache). Chain `.addDaemon()` calls for each. Use the `requires` array to control startup order — daemons wait for their dependencies' health checks to pass before starting. Each daemon gets its own volume mounts, env vars, and health check.

**Reference:** [Main](main.md#basic-structure) · [Run a PostgreSQL Sidecar](recipe-postgresql.md) · [Run a MySQL/MariaDB Sidecar](recipe-mysql.md) · [Run a Redis/Valkey Cache](recipe-valkey.md)
