# TestFlight deployment

- App: PlutoSAT
- Bundle ID: `de.jvim.plutosat`
- Apple Developer team: `UW3RU82G9M` (Johannes Valouch)
- App Store Connect app ID: `6831051449`
- App Store Connect: https://appstoreconnect.apple.com/apps/6831051449/testflight
- Requested tester: `johannes@valouch.me` (external tester; this address is not an eligible internal App Store Connect user)
- Automatic distribution to future internal builds is disabled.

The release includes a privacy manifest for app-owned preferences and elapsed-time calculations, plus the standard system-encryption export declaration. Uplink capture timestamps are elapsed time from capture start; raw host uptime is not transmitted.

## Build and upload

```sh
xcodebuild -project ios/PlutoSAT.xcodeproj -scheme PlutoSAT \
  -configuration Release -destination 'generic/platform=iOS' \
  -derivedDataPath ios/DerivedDataRelease \
  -archivePath ios/build/TestFlight/PlutoSAT-de-jvim.xcarchive \
  -allowProvisioningUpdates archive

xcodebuild -exportArchive \
  -archivePath ios/build/TestFlight/PlutoSAT-de-jvim.xcarchive \
  -exportOptionsPlist ios/ExportOptions-TestFlight.plist \
  -exportPath ios/build/TestFlight/export-de-jvim \
  -allowProvisioningUpdates
```

The export options upload to App Store Connect, allow external TestFlight distribution, upload symbols, and manage build numbering. They do not submit an App Store release. Signing uses the developer account already configured in Xcode; no API key or password is stored in this repository.

## Latest verification

5 November 2026: signed Release archive succeeded; all 18 simulator tests passed after the elapsed-capture-time adjustment; upload of `de.jvim.plutosat` succeeded. Apple must finish processing before the build can be assigned to a tester group. The external tester invitation and any required Beta App Review are separate steps from the upload.
