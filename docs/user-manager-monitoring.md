# Monitor local user managers

On `mts11`, for operation without a policy file, set the following in the environment of the MCP service running as `monitoring-mcp`.

```ini
MCP_USER_ACCOUNTS=apps
```

For multiple managers, use a comma-separated list such as `apps,media`. Whitespace around entries in the allowlist is ignored. Account selectors are matched exactly. The keywords `system`, `user`, and `both` are reserved regardless of case, and the API recognizes them even with surrounding whitespace. A blank or unset allowlist disables explicit account selection. After an allowlist match, the server resolves the name in the local `/etc/passwd` database and constructs `unix:path=/run/user/<uid>/bus`.

Each of `list_services`, `list_timers`, and `get_unit_status` requires `scope`. Use `"system"` for the system manager, `"user"` for the MCP process's own session bus, or a configured name such as `"apps"`. The tools reject `"both"`.

```json
{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"get_unit_status","arguments":{"scope":"apps","unit":"audiobookshelf-app.service"}}}
```

Selected user records have `"scope": "user"` and `"account": "apps"`. Listings also report the account when filters yield an empty result. Selected unit status reports live state and direct dependency failures. Its `recent_transitions` array is empty. Each selected-account request has a five-second deadline for lookup, connection, and D-Bus reads.

Account lookup, socket, connection, and authorization failures share JSON-RPC code `-32602` with `error.data` equal to `{"code":"user_scope_unavailable","message":"Requested user scope is unavailable","details":{}}`. The server logs the underlying failure.

## D-Bus allowlist for the Ansible deployment

On each monitored account's **session bus**, allow the following for the connecting identity `monitoring-mcp`. The client authenticates as that identity using Unix credentials with SASL `AUTH EXTERNAL`, negotiates Unix FD support with `NEGOTIATE_UNIX_FD`, and sends `BEGIN`. It then registers with the broker using `Hello`. Permit normal solicited method returns and error replies from the broker and systemd.

| Destination | Object path | Interface | Method | Body |
|---|---|---|---|---|
| `org.freedesktop.DBus` | `/org/freedesktop/DBus` | `org.freedesktop.DBus` | `Hello` | Empty. |
| `org.freedesktop.systemd1` | `/org/freedesktop/systemd1` | `org.freedesktop.systemd1.Manager` | `GetUnit` | One unit name, including direct dependencies of the inspected unit. |
| `org.freedesktop.systemd1` | `/org/freedesktop/systemd1` | `org.freedesktop.systemd1.Manager` | `ListUnits` | Empty. Used by the two listing tools. |
| `org.freedesktop.systemd1` | `/org/freedesktop/systemd1` | `org.freedesktop.DBus.Properties` | `Get` | Two strings, `org.freedesktop.systemd1.Manager` and `SystemState`. Used by the Kuma probe. |
| `org.freedesktop.systemd1` | `/org/freedesktop/systemd1/unit/<escaped-unit-name>` | `org.freedesktop.DBus.Properties` | `Get` | Two strings, the target interface and one property name from the table below. |

The unit path comes from `GetUnit` or `ListUnits`. For example, the path for `audiobookshelf-app.service` is `/org/freedesktop/systemd1/unit/audiobookshelf_2dapp_2eservice`.

| Target interface in `Properties.Get` | Properties used |
|---|---|
| `org.freedesktop.systemd1.Unit` | `Description`, `LoadState`, `ActiveState`, `SubState`, `Requires`, `Wants`, `UnitFileState`, `ActiveEnterTimestamp` |
| `org.freedesktop.systemd1.Service` | `MainPID`, `ExecMainStatus`, `Result`, `ExecMainStartTimestamp` for `since_last_start` |
| `org.freedesktop.systemd1.Timer` | `NextElapseUSecRealtime`, `LastTriggerUSec`, `Unit`, `Persistent`, `Result` |

The selected-account client uses uncached property reads with bus activation disabled. Its setup requires no `AddMatch`, `GetNameOwner`, `Introspect`, `Properties.GetAll`, or manager socket access.

### Property disclosure on mts11

**Use direct D-Bus property access only if the deployment accepts disclosure of other readable properties on every object it grants.** Standard D-Bus XML policy matches message headers. It cannot match the interface and property arguments to `Properties.Get`. Even a rule limited to an exact service object permits other readable properties on that object, including its configured `Environment` values. A rule with no object path would extend that access to all objects owned by the systemd destination. [D-Bus XML policy reference](https://dbus.freedesktop.org/doc/dbus-daemon.1.html) · [systemd D-Bus API](https://www.freedesktop.org/software/systemd/man/262/org.freedesktop.systemd1.html)

If `monitoring-mcp` may read only the fields in the table, leave direct `Properties.Get` access ungranted. That deployment needs a separate relay that validates the target object, interface, and property before reading the property on behalf of the monitoring identity. The current direct client does not implement a relay transport.

If the maintainer accepts disclosure for particular objects, Ansible can generate exact `send_path` rules for those units and their inspected dependencies. A service listing with `"name_contains": "audiobookshelf-app.service"` can use this rule when Audiobookshelf is the only match. Listings that read properties on other units require additional approved paths. This example shows the fixed path for Audiobookshelf alongside the connection and manager method rules.

```xml
<policy user="monitoring-mcp">
  <allow send_type="method_call" send_destination="org.freedesktop.DBus"
         send_path="/org/freedesktop/DBus" send_interface="org.freedesktop.DBus"
         send_member="Hello"/>
  <allow send_type="method_call" send_destination="org.freedesktop.systemd1"
         send_path="/org/freedesktop/systemd1" send_interface="org.freedesktop.systemd1.Manager"
         send_member="GetUnit"/>
  <allow send_type="method_call" send_destination="org.freedesktop.systemd1"
         send_path="/org/freedesktop/systemd1" send_interface="org.freedesktop.systemd1.Manager"
         send_member="ListUnits"/>
  <allow send_type="method_call" send_destination="org.freedesktop.systemd1"
         send_path="/org/freedesktop/systemd1"
         send_interface="org.freedesktop.DBus.Properties" send_member="Get"/>
  <allow send_type="method_call" send_destination="org.freedesktop.systemd1"
         send_path="/org/freedesktop/systemd1/unit/audiobookshelf_2dapp_2eservice"
         send_interface="org.freedesktop.DBus.Properties" send_member="Get"/>
</policy>
```

### Uptime Kuma

Configure HTTP(S) monitors with method `GET`, expected status `200`, and the `Authorization: Bearer <MCP_API_TOKEN>` header.

| Check | URL on mts11 with the default port |
|---|---|
| System manager | `http://mts11:8080/systemd/system/status` |
| Apps user manager | `http://mts11:8080/systemd/apps/status` |

Use the deployed origin if Kuma connects through a proxy or different port. The public process liveness endpoint is `http://mts11:8080/health`. The apps probe returns `200` for `running`, `503 systemd_not_running` with the observed state for other states, and `503 systemd_query_unavailable` for account lookup, connection, permission or property failures.

The apps probe requires the connection and `Hello` rules above plus the exact manager-object `Properties.Get` rule for `monitoring-mcp`. The latter permits all readable properties on that object. Keep `GetAll`, `Set`, and manager control methods denied. The deployment policy check should run as `monitoring-mcp` and assert that reading `org.freedesktop.systemd1.Manager.SystemState` succeeds.

### Optional access policy

Start the server with `--policy-file /etc/monitoring-mcp/policy.json`. Policy keys under `users` replace `MCP_USER_ACCOUNTS` when a file is configured. Without a file, monitoring uses the legacy scopes and account allowlist, and all unit control is forbidden. An explicitly configured file must be readable and valid at startup.

```json
{
  "version": 1,
  "system": {
    "manager": ["read"],
    "units": {
      "nginx.service": ["read", "logs"]
    }
  },
  "users": {
    "apps": {
      "manager": ["read"],
      "units": {
        "audiobookshelf-app.service": ["read", "logs", "manage"],
        "podman-auto-update.timer": ["read"]
      }
    }
  }
}
```

Permissions are independent. Manager-level `read` authorizes health. Unit-level `read` authorizes live status and listing visibility. `logs` authorizes exact-unit log access. `manage` authorizes `start`, `stop`, and `restart` through `manage_unit`. Omitted grants deny access. Use named scopes with a policy instead of the legacy `user` scope.

Generate the JSON policy and the broker rules from the same inventory. Keep discovered dependencies out of the policy unless explicitly approved. Policy-mode live status reads `Unit.Id` to verify the canonical name. Grant `Properties.Get` on each needed unit object as described above.

### Journal access

Grant the process journal access with `SupplementaryGroups=systemd-journal`. The recent-logs resource returns logs from all units with a `logs` grant. A broad `list_logs` call returns only approved logs in the selected scope. Named records match trusted `_SYSTEMD_OWNER_UID` and `_SYSTEMD_USER_UNIT`. System records match `_SYSTEMD_UNIT` and exclude user-managed records and the `user@1001.service`-style wrappers that enclose user managers. The service checks origin before counting records or accepting continuation cursors.

Run the Podman smoke test on mts11 as `monitoring-mcp` with the service's supplementary group and a built binary.

```sh
SMOKE_USER_ACCOUNT=apps SMOKE_JOURNAL_UNIT=audiobookshelf-app.service scripts/smoke-test.sh
```

With only `SMOKE_USER_ACCOUNT=apps`, the regular smoke test checks the named manager, service listings, and timer listings.

### Unit control

The example policy grants control only on `apps/audiobookshelf-app.service`. To enable it in the bus policy, permit `Manager.LoadUnit` on `/org/freedesktop/systemd1` plus `Properties.Get` and the three members `Start`, `Stop`, and `Restart` of `org.freedesktop.systemd1.Unit` on the exact `/org/freedesktop/systemd1/unit/audiobookshelf_2dapp_2eservice` path. Scope permits to the `monitoring-mcp` sender and `org.freedesktop.systemd1` destination. Keep the manager control methods denied. The manager must also authorize the executing identity to enqueue jobs. The system bus may require host authorization in addition to its broker rules. [systemd D-Bus API](https://www.freedesktop.org/software/systemd/man/latest/org.freedesktop.systemd1.html#Unit%20Objects)

A successful call returns a queued job path. Systemd dependency rules can pull in other units, and the controlled unit may perform its own side effects. Grant `manage` only for units whose resulting behavior API token holders may trigger.
