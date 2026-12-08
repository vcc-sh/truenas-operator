# Coverage

Written by `scripts/coverage.py` from the API dump (v25.10.5) and
`crates/truenas-operator/kinds.toml`; do not edit. Status is maintained in the overlay:
`planned` (listed), `implemented` (reconciles), `verified` (exercised against a TrueNAS VM).

| | |
|---|---|
| Services in the dump | 117 |
| Kinds | 82 |
| planned | 68 |
| implemented | 14 |
| verified | 0 |

## `storage.truenas.vcc.sh`

| Service | Shape | Kind | Writes | Data | Status |
|---|---|---|---|---|---|
| `cloud_backup` | collection | `CloudBackup` | call |  | planned |
| `cloudsync` | collection | `CloudSyncTask` | call |  | planned |
| `cloudsync.credentials` | collection | `CloudCredential` | call |  | planned |
| `disk` | collection | `Disk` | call |  | planned |
| `keychaincredential` | collection | `KeychainCredential` | call |  | planned |
| `pool.dataset` | collection | `Dataset` | call | data-bearing | implemented |
| `pool.scrub` | collection | `ScrubTask` | call |  | planned |
| `pool.snapshot` | collection | `Snapshot` | call | data-bearing | planned |
| `pool.snapshottask` | collection | `SnapshotTask` | call |  | implemented |
| `replication` | collection | `ReplicationTask` | call |  | implemented |
| `replication.config` | singleton | `ReplicationSettings` | call |  | planned |
| `rsynctask` | collection | `RsyncTask` | call |  | planned |

## `sharing.truenas.vcc.sh`

| Service | Shape | Kind | Writes | Data | Status |
|---|---|---|---|---|---|
| `fc.fc_host` | collection | `FcHost` | call |  | planned |
| `fcport` | collection | `FcPort` | call |  | planned |
| `iscsi.auth` | collection | `IscsiAuth` | call |  | planned |
| `iscsi.extent` | collection | `IscsiExtent` | call | data-bearing | planned |
| `iscsi.global` | singleton | `IscsiGlobalSettings` | call |  | planned |
| `iscsi.initiator` | collection | `IscsiInitiator` | call |  | planned |
| `iscsi.portal` | collection | `IscsiPortal` | call |  | planned |
| `iscsi.target` | collection | `IscsiTarget` | call |  | planned |
| `iscsi.targetextent` | collection | `IscsiTargetExtent` | call |  | planned |
| `nfs` | singleton | `NfsSettings` | call |  | implemented |
| `nvmet.global` | singleton | `NvmetGlobalSettings` | call |  | planned |
| `nvmet.host` | collection | `NvmetHost` | call |  | planned |
| `nvmet.host_subsys` | collection | `NvmetHostSubsystem` | call |  | planned |
| `nvmet.namespace` | collection | `NvmetNamespace` | call |  | planned |
| `nvmet.port` | collection | `NvmetPort` | call |  | planned |
| `nvmet.port_subsys` | collection | `NvmetPortSubsystem` | call |  | planned |
| `nvmet.subsys` | collection | `NvmetSubsystem` | call |  | planned |
| `sharing.nfs` | collection | `NfsShare` | call |  | implemented |
| `sharing.smb` | collection | `SmbShare` | call |  | implemented |
| `smb` | singleton | `SmbSettings` | call |  | implemented |

## `accounts.truenas.vcc.sh`

| Service | Shape | Kind | Writes | Data | Status |
|---|---|---|---|---|---|
| `api_key` | collection | `ApiKey` | call |  | planned |
| `auth.twofactor` | singleton | `TwoFactorSettings` | call |  | planned |
| `filesystem.acltemplate` | collection | `AclTemplate` | call |  | planned |
| `group` | collection | `Group` | call |  | implemented |
| `privilege` | collection | `Privilege` | call |  | planned |
| `user` | collection | `User` | call |  | implemented |

## `system.truenas.vcc.sh`

| Service | Shape | Kind | Writes | Data | Status |
|---|---|---|---|---|---|
| `acme.dns.authenticator` | collection | `AcmeDnsAuthenticator` | call |  | planned |
| `alertclasses` | singleton | `AlertClassesSettings` | call |  | planned |
| `alertservice` | collection | `AlertService` | call |  | planned |
| `audit` | singleton | `AuditSettings` | call |  | planned |
| `catalog` | singleton | `CatalogSettings` | call |  | planned |
| `certificate` | collection | `Certificate` | job |  | planned |
| `cronjob` | collection | `CronTask` | call |  | implemented |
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
| `service` | collection | `SystemService` | call |  | implemented |
| `snmp` | singleton | `SnmpSettings` | call |  | planned |
| `ssh` | singleton | `SshSettings` | call |  | implemented |
| `support` | singleton | `SupportSettings` | call |  | planned |
| `system.advanced` | singleton | `SystemAdvancedSettings` | call |  | planned |
| `system.general` | singleton | `SystemGeneralSettings` | call |  | planned |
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
| `staticroute` | collection | `StaticRoute` | call |  | planned |

## `virt.truenas.vcc.sh`

| Service | Shape | Kind | Writes | Data | Status |
|---|---|---|---|---|---|
| `vm` | collection | `VirtualMachine` | call | data-bearing | implemented |
| `vm.device` | collection | `VmDevice` | call |  | implemented |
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
