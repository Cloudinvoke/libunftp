"""Exercise ftplib's real command sequences and strict TLS upload shutdown.

Use both data connection directions: the same filesystem lifecycle must work
whether the client connects to the server or accepts the server's connection.
"""
import ftplib
import io
import os
import ssl
import sys

for secure in (False, True):
    context = ssl._create_unverified_context()
    ftp = ftplib.FTP_TLS(context=context) if secure else ftplib.FTP()
    ftp.connect('127.0.0.1', int(sys.argv[1]), timeout=10)
    ftp.login()
    if secure:
        ftp.prot_p()
    for passive in (True, False):
        ftp.set_pasv(passive)
        # ftplib reads the new path from the quoted 257 reply.
        assert ftp.mkd('directory') == '/directory'
        ftp.cwd('directory')
        if os.name == 'posix':
            # Check client decoding too: doubled quotes must round-trip as one quote.
            name = 'say "hi"'
            expected = '/directory/' + name
            assert ftp.mkd(name) == expected
            ftp.cwd(name)
            assert ftp.pwd() == expected
            ftp.cwd('..')
            # ftplib only sends CDUP for a bare '..', so check that CWD resolves it as well.
            ftp.cwd('./' + name + '/..')
            assert ftp.pwd() == '/directory', ftp.pwd()
            ftp.rmd(name)
        ftp.storbinary('STOR original', io.BytesIO(b'hello'))
        # Appending must preserve the prefix; REST must return only the suffix.
        ftp.storbinary('APPE original', io.BytesIO(b' world'))
        assert ftp.size('original') == 11
        assert ftp.sendcmd('MDTM original').startswith('213 ')
        assert 'original' in ftp.nlst()
        assert any(name == 'original' for name, facts in ftp.mlsd())
        mlst = ftp.sendcmd('MLST /directory/original').splitlines()
        assert len(mlst) == 3 and mlst[0].startswith('250-') and mlst[2].startswith('250 '), mlst
        assert mlst[1].startswith(' type=file;size=11;') and mlst[1].endswith(' /directory/original'), mlst
        # A relative path starts at the working directory, not at the root.
        assert ftp.sendcmd('MLST original').splitlines()[1].startswith(' type=file;size=11;')
        try:
            ftp.sendcmd('MLST /directory/missing')
        except ftplib.error_perm as error:
            assert str(error).startswith('550 '), error
        else:
            raise AssertionError('MLST accepted a missing path')
        listing = []
        ftp.retrlines('LIST', listing.append)
        assert any('original' in line for line in listing)
        ftp.rename('original', 'renamed')
        data = bytearray()
        ftp.retrbinary('RETR renamed', data.extend, rest=6)
        assert data == b'world', data
        # ftplib does not send REST 0 after a failure, so an offset the server kept would
        # leave the old prefix in front of this upload.
        try:
            ftp.retrbinary('RETR missing', data.extend, rest=6)
        except ftplib.error_perm as error:
            assert str(error).startswith('550 '), error
        else:
            raise AssertionError('RETR accepted a missing path')
        ftp.storbinary('STOR renamed', io.BytesIO(b'replaced'))
        data = bytearray()
        ftp.retrbinary('RETR renamed', data.extend)
        assert data == b'replaced', data
        ftp.delete('renamed')
        ftp.cwd('..')
        ftp.rmd('directory')
    if secure:
        ftp.prot_c()
        # CCC freezes protection settings; a later upgrade must be rejected.
        ftp.ccc()
        data = bytearray()
        ftp.retrbinary('RETR payload', data.extend)
        assert data == b'real FTP client interoperability\n'
        for command in ('PBSZ 0', 'PROT P', 'AUTH TLS'):
            try:
                ftp.sendcmd(command)
            except ftplib.error_perm as error:
                assert str(error).startswith('534' if command == 'AUTH TLS' else '503'), error
            else:
                raise AssertionError(command + ' accepted after CCC')
    ftp.quit()
