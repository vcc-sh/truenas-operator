# Coverage

Written by `scripts/coverage.py` from the API dump (v25.10.5) and
`crates/truenas-operator/kinds.toml`; do not edit. Status is maintained in the overlay:
`planned` (listed), `implemented` (reconciles), `verified` (exercised against a TrueNAS VM).

| | |
|---|---|
| Services in the dump | 117 |
| Kinds | 82 |
| planned | 0 |
| implemented | 15 |
| verified | 67 |

## `storage.truenas.vcc.sh`

| Service | Shape | Kind | Writes | Data | Status |
|---|---|---|---|---|---|
| `cloud_backup` | collection | `CloudBackup` | call |  | implemented |
| `cloudsync` | collection | `CloudSyncTask` | call |  | verified |
| `cloudsync.credentials` | collection | `CloudCredential` | call |  | verified |
| `disk` | collection | `Disk` | call |  | implemented |
| `keychaincredential` | collection | `KeychainCredential` | call |  | verified |
| `pool.dataset` | collection | `Dataset` | call | data-bearing | verified |
| `pool.scrub` | collection | `ScrubTask` | call |  | verified |
| `pool.snapshot` | collection | `Snapshot` | call | data-bearing | verified |
| `pool.snapshottask` | collection | `SnapshotTask` | call |  | verified |
| `replication` | collection | `ReplicationTask` | call |  | verified |
| `replication.config` | singleton | `ReplicationSettings` | call |  | verified |
| `rsynctask` | collection | `RsyncTask` | call |  | verified |

## `sharing.truenas.vcc.sh`

| Service | Shape | Kind | Writes | Data | Status |
|---|---|---|---|---|---|
| `fc.fc_host` | collection | `FcHost` | call |  | implemented |
| `fcport` | collection | `FcPort` | call |  | implemented |
| `iscsi.auth` | collection | `IscsiAuth` | call |  | verified |
| `iscsi.extent` | collection | `IscsiExtent` | call | data-bearing | verified |
| `iscsi.global` | singleton | `IscsiGlobalSettings` | call |  | verified |
| `iscsi.initiator` | collection | `IscsiInitiator` | call |  | verified |
| `iscsi.portal` | collection | `IscsiPortal` | call |  | verified |
| `iscsi.target` | collection | `IscsiTarget` | call |  | verified |
| `iscsi.targetextent` | collection | `IscsiTargetExtent` | call |  | verified |
| `nfs` | singleton | `NfsSettings` | call |  | verified |
| `nvmet.global` | singleton | `NvmetGlobalSettings` | call |  | verified |
| `nvmet.host` | collection | `NvmetHost` | call |  | verified |
| `nvmet.host_subsys` | collection | `NvmetHostSubsystem` | call |  | verified |
| `nvmet.namespace` | collection | `NvmetNamespace` | call | data-bearing | verified |
| `nvmet.port` | collection | `NvmetPort` | call |  | verified |
| `nvmet.port_subsys` | collection | `NvmetPortSubsystem` | call |  | verified |
| `nvmet.subsys` | collection | `NvmetSubsystem` | call |  | verified |
| `sharing.nfs` | collection | `NfsShare` | call |  | verified |
| `sharing.smb` | collection | `SmbShare` | call |  | verified |
| `smb` | singleton | `SmbSettings` | call |  | verified |

## `accounts.truenas.vcc.sh`

| Service | Shape | Kind | Writes | Data | Status |
|---|---|---|---|---|---|
| `api_key` | collection | `ApiKey` | call |  | verified |
| `auth.twofactor` | singleton | `TwoFactorSettings` | call |  | verified |
| `filesystem.acltemplate` | collection | `AclTemplate` | call |  | verified |
| `group` | collection | `Group` | call |  | verified |
| `privilege` | collection | `Privilege` | call |  | verified |
| `user` | collection | `User` | call |  | verified |

## `system.truenas.vcc.sh`

| Service | Shape | Kind | Writes | Data | Status |
|---|---|---|---|---|---|
| `acme.dns.authenticator` | collection | `AcmeDnsAuthenticator` | call |  | verified |
| `alertclasses` | singleton | `AlertClassesSettings` | call |  | verified |
| `alertservice` | collection | `AlertService` | call |  | verified |
| `audit` | singleton | `AuditSettings` | call |  | verified |
| `catalog` | singleton | `CatalogSettings` | call |  | verified |
| `certificate` | collection | `Certificate` | job |  | verified |
| `cronjob` | collection | `CronTask` | call |  | verified |
| `directoryservices` | singleton | `DirectoryServicesSettings` | job |  | implemented |
| `failover` | singleton | `FailoverSettings` | call |  | implemented |
| `initshutdownscript` | collection | `InitShutdownScript` | call |  | verified |
| `ipmi.lan` | collection | `IpmiLan` | call |  | implemented |
| `jbof` | collection | `Jbof` | call |  | implemented |
| `kerberos` | singleton | `KerberosSettings` | call |  | verified |
| `kerberos.keytab` | collection | `KerberosKeytab` | call |  | implemented |
| `kerberos.realm` | collection | `KerberosRealm` | call |  | verified |
| `kmip` | singleton | `KmipSettings` | job |  | implemented |
| `mail` | singleton | `MailSettings` | call |  | verified |
| `pool.resilver` | singleton | `ResilverSettings` | call |  | verified |
| `reporting` | singleton | `ReportingSettings` | call |  | verified |
| `reporting.exporters` | collection | `ReportingExporter` | call |  | verified |
| `service` | collection | `SystemService` | call |  | verified |
| `snmp` | singleton | `SnmpSettings` | call |  | verified |
| `ssh` | singleton | `SshSettings` | call |  | verified |
| `support` | singleton | `SupportSettings` | call |  | verified |
| `system.advanced` | singleton | `SystemAdvancedSettings` | call |  | verified |
| `system.general` | singleton | `SystemGeneralSettings` | call |  | verified |
| `system.ntpserver` | collection | `NtpServer` | call |  | verified |
| `system.security` | singleton | `SystemSecuritySettings` | job |  | verified |
| `systemdataset` | singleton | `SystemDatasetSettings` | job |  | verified |
| `tn_connect` | singleton | `TrueNasConnectSettings` | call |  | implemented |
| `truecommand` | singleton | `TrueCommandSettings` | call |  | implemented |
| `tunable` | collection | `Tunable` | job |  | verified |
| `update` | singleton | `UpdateSettings` | call |  | verified |
| `ups` | singleton | `UpsSettings` | call |  | implemented |

## `network.truenas.vcc.sh`

| Service | Shape | Kind | Writes | Data | Status |
|---|---|---|---|---|---|
| `ftp` | singleton | `FtpSettings` | call |  | verified |
| `interface` | collection | `Interface` | call |  | verified (observe-only: an interface change needs interface.commit and interface.checkin, which can cut the operator off from the box; it gets a design of its own) |
| `network.configuration` | singleton | `NetworkSettings` | call |  | verified (observe-only: a hostname, gateway or nameserver change can cut the operator off from the box; it gets a design of its own) |
| `staticroute` | collection | `StaticRoute` | call |  | verified (observe-only: a route change needs interface.commit and interface.checkin, which can cut the operator off from the box; it gets a design of its own) |

## `virt.truenas.vcc.sh`

| Service | Shape | Kind | Writes | Data | Status |
|---|---|---|---|---|---|
| `vm` | collection | `VirtualMachine` | call | data-bearing | verified |
| `vm.device` | collection | `VmDevice` | call |  | verified |
| `vmware` | collection | `VmwareSnapshot` | call |  | implemented |

## `apps.truenas.vcc.sh`

| Service | Shape | Kind | Writes | Data | Status |
|---|---|---|---|---|---|
| `app` | collection | `App` | job | data-bearing | verified |
| `app.registry` | collection | `AppRegistry` | call |  | implemented |
| `docker` | singleton | `DockerSettings` | job |  | verified |

## Left out on purpose

| Service | Shape | Why |
|---|---|---|
| `pool` | collection | Pools are created from disks once, by hand, and never reconciled (the spec has no Pool kind). |

## Not covered by a kind

Reachable through `truenasctl call` only. An `uncovered collection` or `uncovered singleton`
row is a missing kind or a missing `[[excluded]]` entry.

| Service | Shape |
|---|---|
| `alert` | actions only |
| `app.image` | actions only |
| `app.ix_volume` | actions only |
| `auth` | actions only |
| `boot` | actions only |
| `boot.environment` | actions only |
| `config` | actions only |
| `core` | actions only |
| `device` | actions only |
| `dns` | actions only |
| `docker.network` | actions only |
| `enclosure.label` | actions only |
| `enclosure2` | actions only |
| `failover.disabled` | actions only |
| `failover.reboot` | actions only |
| `fc` | actions only |
| `filesystem` | actions only |
| `hardware.virtualization` | actions only |
| `idmap` | actions only |
| `ipmi` | actions only |
| `ipmi.chassis` | actions only |
| `ipmi.sel` | actions only |
| `network.general` | actions only |
| `rdma` | actions only |
| `route` | actions only |
| `system` | actions only |
| `system.global` | actions only |
| `system.reboot` | actions only |
| `system.security.info` | actions only |
| `truenas` | actions only |
| `webui.crypto` | actions only |
| `webui.enclosure` | actions only |
| `webui.main.dashboard` | actions only |
| `zfs.resource` | actions only |
