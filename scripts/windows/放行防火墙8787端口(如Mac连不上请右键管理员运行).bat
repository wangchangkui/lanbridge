@echo off
title LanBridge Firewall (TCP 8787 + WebRTC UDP 18788)
netsh advfirewall firewall delete rule name="LanBridge 8787" >nul 2>&1
netsh advfirewall firewall delete rule name="LanBridge WebRTC 18788" >nul 2>&1
netsh advfirewall firewall add rule name="LanBridge 8787" dir=in action=allow protocol=TCP localport=8787 profile=any
netsh advfirewall firewall add rule name="LanBridge WebRTC 18788" dir=in action=allow protocol=UDP localport=18788 profile=any
if errorlevel 1 (
    echo.
    echo Please right-click this file and select Run as Administrator.
) else (
    echo.
    echo Done! TCP 8787 and WebRTC UDP 18788 are now allowed in Windows Firewall.
)
pause
