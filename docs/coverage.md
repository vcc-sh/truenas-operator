# Coverage

Written by `scripts/coverage.py` from the API dump (v25.10.5) and
`crates/truenas-operator/kinds.toml`; do not edit. Status is maintained in the overlay:
`planned` (listed), `implemented` (reconciles), `verified` (exercised against a TrueNAS VM).

| | |
|---|---|
| Services in the dump | 117 |
| Kinds | 82 |
| planned | 41 |
| implemented | 27 |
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
| `api_key` | collection | `ApiKey` | call |  | planned |
| `auth.twofactor` | singleton | `TwoFactorSettings` | call |  | planned |
| `filesystem.acltemplate` | collection | `AclTemplate` | call |  | planned |
| `group` | collection | `Group` | call |  | verified |
| `privilege` | collection | `Privilege` | call |  | planned |
| `user` | collection | `User` | call |  | verified |

## `system.truenas.vcc.sh`

| Service | Shape | Kind | Writes | Data | Status |
|---|---|---|---|---|---|
| `acme.dns.authenticator` | collection | `AcmeDnsAuthenticator` | call |  | planned |
| `alertclasses` | singleton | `AlertClassesSettings` | call |  | planned |
| `alertservice` | collection | `AlertService` | call |  | planned |
| `audit` | singleton | `AuditSettings` | call |  | planned |
| `catalog` | singleton | `CatalogSettings` | call |  | planned |
| `certificate` | collection | `Certificate` | job |  | planned |
| `cronjob` | collection | `CronTask` | call |  | verified |
| `directoryservices` | singleton | `DirectoryServicesSettings` | job |  | planned |
| `failover` | singleton | `FailoverSettings` | call |  | planned |
| `initshutdownscript` | collection | `InitShutdownScript` | call |  | planned |
| `ipmi.lan` | collection | `IpmiLan` | call |  | planned |
| `jbof` | collection | `Jbof` | call |  | planned |
| `kerberos` | singleton | `KerberosSettings` | call |  | planned |
| `kerberos.keytab` | collection | `KerberosKeytab` | call |  | planned |
| `kerberos.realm` | collection | `KerberosRealm` | call |  | planned |
| `kmip` | singleton | `KmipSettings` | job |  | planned |
| `mail` | singleton | `MailSettings` | call |  | planned |
| `pool.resilver` | singleton | `ResilverSettings` | call |  | planned |
| `reporting` | singleton | `ReportingSettings` | call |  | planned |
| `reporting.exporters` | collection | `ReportingExporter` | call |  | planned |
| `service` | collection | `SystemService` | call |  | verified |
| `snmp` | singleton | `SnmpSettings` | call |  | planned |
| `ssh` | singleton | `SshSettings` | call |  | verified |
| `support` | singleton | `SupportSettings` | call |  | planned |
| `system.advanced` | singleton | `SystemAdvancedSettings` | call |  | planned |
| `system.general` | singleton | `SystemGeneralSettings` | call |  | implemented |
| `system.ntpserver` | collection | `NtpServer` | call |  | planned |
| `system.security` | singleton | `SystemSecuritySettings` | job |  | planned |
| `systemdataset` | singleton | `SystemDatasetSettings` | job |  | planned |
| `tn_connect` | singleton | `TrueNasConnectSettings` | call |  | planned |
| `truecommand` | singleton | `TrueCommandSettings` | call |  | planned |
| `tunable` | collection | `Tunable` | job |  | planned |
| `update` | singleton | `UpdateSettings` | call |  | planned |
| `ups` | singleton | `UpsSettings` | call |  | planned |

## `network.truenas.vcc.sh`

| Service | Shape | Kind | Writes | Data | Status |
|---|---|---|---|---|---|
| `ftp` | singleton | `FtpSettings` | call |  | planned |
| `interface` | collection | `Interface` | call |  | planned |
| `network.configuration` | singleton | `NetworkSettings` | call |  | planned |
| `staticroute` | collection | `StaticRoute` | call |  | implemented (observe-only: a route change needs interface.commit and interface.checkin, which can cut the operator off from the box; it gets a design of its own) |

## `virt.truenas.vcc.sh`

| Service | Shape | Kind | Writes | Data | Status |
|---|---|---|---|---|---|
| `vm` | collection | `VirtualMachine` | call | data-bearing | verified |
| `vm.device` | collection | `VmDevice` | call |  | verified |
| `vmware` | collection | `VmwareSnapshot` | call |  | planned |

## `apps.truenas.vcc.sh`

| Service | Shape | Kind | Writes | Data | Status |
|---|---|---|---|---|---|
| `app` | collection | `App` | job | data-bearing | planned |
| `app.registry` | collection | `AppRegistry` | call |  | planned |
| `docker` | singleton | `DockerSettings` | job |  | planned |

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
