// 真实产物执行器要求数据目录由当前用户持有，且访问名单不继承其他主体。
import { execFile } from "node:child_process";
import { mkdir } from "node:fs/promises";
import { join } from "node:path";
import { promisify } from "node:util";

const applyPrivateAcl = `
$ErrorActionPreference = 'Stop'
$fixturePath = $env:CODEAGENT_BROWSER_FIXTURE_DIRECTORY
$currentUser = [System.Security.Principal.WindowsIdentity]::GetCurrent().User
$privateAcl = [System.Security.AccessControl.DirectorySecurity]::new()
$privateAcl.SetAccessRuleProtection($true, $false)
$privateAcl.SetOwner($currentUser)
foreach ($principal in @($currentUser, [System.Security.Principal.SecurityIdentifier]::new('S-1-5-18'), [System.Security.Principal.SecurityIdentifier]::new('S-1-5-32-544'))) {
    $rule = [System.Security.AccessControl.FileSystemAccessRule]::new($principal, 'FullControl', 'ContainerInherit,ObjectInherit', 'None', 'Allow')
    $privateAcl.AddAccessRule($rule)
}
if (Test-Path -LiteralPath $fixturePath) { throw 'Windows test fixture directory already exists' }
[System.IO.Directory]::CreateDirectory($fixturePath, $privateAcl) | Out-Null
`;

export async function createPrivateFixtureDirectory(path) {
    if (process.platform !== "win32") {
        await mkdir(path, { mode: 0o700 });
        return;
    }
    // 创建时应用 ACL，避免先继承父目录的访问规则再修改已有目录权限。
    const powershell = join(process.env.SystemRoot, "System32", "WindowsPowerShell", "v1.0", "powershell.exe");
    await promisify(execFile)(powershell, ["-NoProfile", "-NonInteractive", "-Command", applyPrivateAcl], {
        windowsHide: true,
        env: { ...process.env, CODEAGENT_BROWSER_FIXTURE_DIRECTORY: path },
    });
}
