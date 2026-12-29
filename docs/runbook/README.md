# Runbook

## What `cave-runtime` does today

These pages are about the program as it is.

| You want to | Read |
|---|---|
| start it, and let people sign in | [Quickstart, section 1](../quickstart.md#1-local-development-single-binary-5-minutes) and [People](../quickstart.md#people) |
| know which variables and options there are | [Quickstart, section 3](../quickstart.md#3-configuration) |
| make a cluster, and say who may ask its ports | [§4.13](04-kubernetes-infrastructure.md#413-a-cluster-of-cave-runtime) |
| run pods on one Linux computer | [Runbook 06](06-one-computer.md) |
| know what is there after a restart or a `kill -9` | [After a restart](04-kubernetes-infrastructure.md#after-a-restart) |
| **start a new version, or go back to an older one** | [Before an update, and after it](04-kubernetes-infrastructure.md#before-an-update-and-after-it) |
| know what a file in the data folder is | the table in [ADR-RUNTIME-DATA-ON-DISK-001](../adr/ADR-RUNTIME-DATA-ON-DISK-001.md#decision) |
| read the numbers with Prometheus, or answer an alert | [Runbook 11](11-numbers-and-alerts.md) |

## The plan of a platform

The other pages describe a platform that is to be built with it. Their commands
and their automatic repairs are goals.

| Page | About |
|---|---|
| [00](00-executive-summary.md), [00.1](00.1-prerequisites-account-setup.md) | summary, and what has to be there before |
| [01](01-architecture-principles.md), [02](02-deployment-profiles.md) | principles and profiles |
| [03](03-cave-ctl-cli-mcp-server.md) | `cave-ctl`, which is not `cavectl` |
| [04](04-kubernetes-infrastructure.md) without §4.13, [05](05-networking-ingress.md) | Kubernetes and the network |
| [10](10-data-platform-postgresql.md) | PostgreSQL |
