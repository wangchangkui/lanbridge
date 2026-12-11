@echo off
title LanBridge Firewall 8787
netsh advfirewall firewall delete rule name="LanBridge 8787" >nul 2>&1
netsh advfirewall firewall add rule name="LanBridge 8787" dir=in action=allow protocol=TCP localport=8787
if errorlevel 1 (
    echo.
    echo Please right-click this file and select Run as Administrator.
) else (
    echo.
    echo Done! Port 8787 is now allowed in Windows Firewall.
)
pause
