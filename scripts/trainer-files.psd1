# The optional trainer menu's files: never in the repository, copied by
# build-release.ps1 from the private folder's trainer\ into the release.
# The host DLL and the menu are refused unless their SHA-256 is the one below.
@{
    Files = @(
        @{ Name = 'ViceHook.dll'; Entry = 'trainer/ViceHook.dll'; Sha256 = '81adb1532212907b597b9acc150198626749b0fdee0d7ed48809e774a687f86c' }
        @{ Name = 'AshleysUtils.asi'; Entry = 'trainer/AshleysUtils.asi'; Sha256 = '34497ccaeb38a1e670ac0b003db1e7cd572200fac9e7b8a2ba999ebf2dca8599' }
    )
}
