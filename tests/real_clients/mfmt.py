"""Check timestamp preservation through a real client's upload/reply lifecycle.

The synthetic backend returns a rounded time so the test detects replies that
merely echo input, regardless of the host filesystem's timestamp precision.
"""
import ftplib
import io
import ssl
import sys


def rejected(ftp, command, code):
    try:
        ftp.sendcmd(command)
    except ftplib.error_perm as error:
        assert str(error).startswith(code + ' '), error
    else:
        raise AssertionError(command + ' unexpectedly succeeded')
    assert ftp.voidcmd('NOOP').startswith('200 ')


for secure in (False, True):
    ftp = (ftplib.FTP_TLS(context=ssl._create_unverified_context())
           if secure else ftplib.FTP())
    with ftp:
        ftp.connect('127.0.0.1', int(sys.argv[1]), timeout=10)
        rejected(ftp, 'MFMT 20200102030405 missing', '530')
        ftp.login()
        if secure:
            ftp.prot_p()
        assert ' MFMT' in ftp.sendcmd('FEAT').splitlines()
        path = 'a file.txt'
        content = b'timestamp updates must preserve these bytes'
        assert ftp.storbinary('STOR ' + path, io.BytesIO(content)).startswith('226 ')
        for timestamp in ('20200102030405', '20200102030405.123'):
            reply = ftp.sendcmd('MFMT ' + timestamp + ' ' + path)
            assert reply == '213 Modify=' + timestamp + '; ' + path, reply
            # MDTM currently reports whole seconds; MFMT retains the stored fraction.
            assert ftp.sendcmd('MDTM ' + path) == '213 20200102030405'
            data = bytearray()
            assert ftp.retrbinary('RETR ' + path, data.extend).startswith('226 ')
            assert data == content, data
        for timestamp in ('20200102030405.', '20200102030405.12a', '20201302030405'):
            rejected(ftp, 'MFMT ' + timestamp + ' ' + path, '501')
        rejected(ftp, 'MFMT 20200102030405 missing', '550')
        ftp.delete(path)
        ftp.quit()

with ftplib.FTP() as ftp:
    ftp.connect('127.0.0.1', int(sys.argv[2]), timeout=10)
    ftp.login()
    assert ' MFMT' in ftp.sendcmd('FEAT').splitlines()
    assert ftp.sendcmd('MFMT 20200102030405.123 epoch') == '213 Modify=20200102030404; epoch'
    ftp.quit()

with ftplib.FTP() as ftp:
    ftp.connect('127.0.0.1', int(sys.argv[3]), timeout=10)
    ftp.login()
    assert ' MFMT' not in ftp.sendcmd('FEAT').splitlines()
    rejected(ftp, 'MFMT 20200102030405 epoch', '502')
    ftp.quit()
