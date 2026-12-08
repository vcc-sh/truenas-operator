# Coverage

Written by `scripts/coverage.py` from the API dump (v25.10.5) and
`crates/truenas-operator/kinds.toml`; do not edit. Status is maintained in the overlay:
`planned` (listed), `implemented` (reconciles), `verified` (exercised against a TrueNAS VM).

| | |
|---|---|
| Services in the dump | 117 |
| Kinds | 82 |
| planned | 0 |
| implemented | 68 |
| verified | 14 |

## `storage.truenas.vcc.sh`

| Service | Shape | Kind | Writes | Data | Status |
|---|---|---|---|---|---|
| `cloud_backup` | collection | `CloudBackup` | call |  | implemented |
| `cloudsync` | collection | `CloudSyncTask` | call |  | implemented |
| `cloudsync.credentials` | collection | `CloudCredential` | call |  | implemented |
| `disk` | collection | `Disk` | call |  | implemented |
| `keychaincredential` | collection | `KeychainCredential` | call |  | implemented |
| `pool.dataset` | collection | `Dataset` | call | data-bearing | verified |
| `pool.scrub` | collection | `ScrubTask` | call |  | implemented |
| `pool.snapshot` | collection | `Snapshot` | call | data-bearing | implemented |
| `pool.snapshottask` | collection | `SnapshotTask` | call |  | verified |
| `replication` | collection | `ReplicationTask` | call |  | verified |
| `replication.config` | singleton | `ReplicationSettings` | call |  | implemented |
| `rsynctask` | collection | `RsyncTask` | call |  | implemented |

## `sharing.truenas.vcc.sh`

| Service | Shape | Kind | Writes | Data | Status |
|---|---|---|---|---|---|
| `fc.fc_host` | collection | `FcHost` | call |  | implemented |
| `fcport` | collection | `FcPort` | call |  | implemented |
| `iscsi.auth` | collection | `IscsiAuth` | call |  | implemented |
| `iscsi.extent` | collection | `IscsiExtent` | call | data-bearing | implemented |
| `iscsi.global` | singleton | `IscsiGlobalSettings` | call |  | implemented |
| `iscsi.initiator` | collection | `IscsiInitiator` | call |  | implemented |
| `iscsi.portal` | collection | `IscsiPortal` | call |  | implemented |
| `iscsi.target` | collection | `IscsiTarget` | call |  | implemented |
| `iscsi.targetextent` | collection | `IscsiTargetExtent` | call |  | implemented |
| `nfs` | singleton | `NfsSettings` | call |  | verified |
| `nvmet.global` | singleton | `NvmetGlobalSettings` | call |  | implemented |
| `nvmet.host` | collection | `NvmetHost` | call |  | implemented |
| `nvmet.host_subsys` | collection | `NvmetHostSubsystem` | call |  | implemented |
| `nvmet.namespace` | collection | `NvmetNamespace` | call | data-bearing | implemented |
| `nvmet.port` | collection | `NvmetPort` | call |  | implemented |
| `nvmet.port_subsys` | collection | `NvmetPortSubsystem` | call |  | implemented |
| `nvmet.subsys` | collection | `NvmetSubsystem` | call |  | implemented |
| `sharing.nfs` | collection | `NfsShare` | call |  | verified |
| `sharing.smb` | collection | `SmbShare` | call |  | verified |
| `smb` | singleton | `SmbSettings` | call |  | verified |

## `accounts.truenas.vcc.sh`

| Service | Shape | Kind | Writes | Data | Status |
|---|---|---|---|---|---|
| `api_key` | collection | `ApiKey` | call |  | implemented |
| `auth.twofactor` | singleton | `TwoFactorSettings` | call |  | implemented |
| `filesystem.acltemplate` | collection | `AclTemplate` | call |  | implemented |
| `group` | collection | `Group` | call |  | verified |
| `privilege` | collection | `Privilege` | call |  | implemented |
| `user` | collection | `User` | call |  | verified |

## `system.truenas.vcc.sh`

| Service | Shape | Kind | Writes | Data | Status |
|---|---|---|---|---|---|
| `acme.dns.authenticator` | collection | `AcmeDnsAuthenticator` | call |  | implemented |
| `alertclasses` | singleton | `AlertClassesSettings` | call |  | implemented |
| `alertservice` | collection | `AlertService` | call |  | implemented |
| `audit` | singleton | `AuditSettings` | call |  | implemented |
| `catalog` | singleton | `CatalogSettings` | call |  | implemented |
| `certificate` | collection | `Certificate` | job |  | implemented |
| `cronjob` | collection | `CronTask` | call |  | verified |
| `directoryservices` | singleton | `DirectoryServicesSettings` | job |  | implemented |
| `failover` | singleton | `FailoverSettings` | call |  | implemented |
| `initshutdownscript` | collection | `InitShutdownScript` | call |  | implemented |
| `ipmi.lan` | collection | `IpmiLan` | call |  | implemented |
| `jbof` | collection | `Jbof` | call |  | implemented |
| `kerberos` | singleton | `KerberosSettings` | call |  | implemented |
| `kerberos.keytab` | collection | `KerberosKeytab` | call |  | implemented |
| `kerberos.realm` | collection | `KerberosRealm` | call |  | implemented |
| `kmip` | singleton | `KmipSettings` | job |  | implemented |
| `mail` | singleton | `MailSettings` | call |  | implemented |
| `pool.resilver` | singleton | `ResilverSettings` | call |  | implemented |
| `reporting` | singleton | `ReportingSettings` | call |  | implemented |
| `reporting.exporters` | collection | `ReportingExporter` | call |  | implemented |
| `service` | collection | `SystemService` | call |  | verified |
| `snmp` | singleton | `SnmpSettings` | call |  | implemented |
| `ssh` | singleton | `SshSettings` | call |  | verified |
| `support` | singleton | `SupportSettings` | call |  | implemented |
| `system.advanced` | singleton | `SystemAdvancedSettings` | call |  | implemented |
| `system.general` | singleton | `SystemGeneralSettings` | call |  | implemented |
| `system.ntpserver` | collection | `NtpServer` | call |  | implemented |
| `system.security` | singleton | `SystemSecuritySettings` | job |  | implemented |
| `systemdataset` | singleton | `SystemDatasetSettings` | job |  | implemented |
| `tn_connect` | singleton | `TrueNasConnectSettings` | call |  | implemented |
| `truecommand` | singleton | `TrueCommandSettings` | call |  | implemented |
| `tunable` | collection | `Tunable` | job |  | implemented |
| `update` | singleton | `UpdateSettings` | call |  | implemented |
| `ups` | singleton | `UpsSettings` | call |  | implemented |

## `network.truenas.vcc.sh`

| Service | Shape | Kind | Writes | Data | Status |
|---|---|---|---|---|---|
| `ftp` | singleton | `FtpSettings` | call |  | implemented |
| `interface` | collection | `Interface` | call |  | implemented (observe-only: an interface change needs interface.commit and interface.checkin, which can cut the operator off from the box; it gets a design of its own) |
| `network.configuration` | singleton | `NetworkSettings` | call |  | implemented (observe-only: a hostname, gateway or nameserver change can cut the operator off from the box; it gets a design of its own) |
| `staticroute` | collection | `StaticRoute` | call |  | implemented (observe-only: a route change needs interface.commit and interface.checkin, which can cut the operator off from the box; it gets a design of its own) |

## `virt.truenas.vcc.sh`

| Service | Shape | Kind | Writes | Data | Status |
|---|---|---|---|---|---|
| `vm` | collection | `VirtualMachine` | call | data-bearing | verified |
| `vm.device` | collection | `VmDevice` | call |  | verified |
| `vmware` | collection | `VmwareSnapshot` | call |  | implemented |

## `apps.truenas.vcc.sh`

| Service | Shape | Kind | Writes | Data | Status |
|---|---|---|---|---|---|
| `app` | collection | `App` | job | data-bearing | implemented |
| `app.registry` | collection | `AppRegistry` | call |  | implemented |
| `docker` | singleton | `DockerSettings` | job |  | implemented |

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
