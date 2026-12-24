import ftplib
import io
import ssl
import sys

port = int(sys.argv[1])
content = b'implicit FTPS\n' * 5000


class ImplicitFTP(ftplib.FTP_TLS):
    """ftplib only supports explicit FTPS, so start TLS before it reads the greeting."""

    def connect(self, host, port, timeout):
        self.host, self.port, self.timeout = host, port, timeout
        self.sock = self.context.wrap_socket(ftplib.socket.create_connection((host, port), timeout))
        self.af = self.sock.family
        self.file = self.sock.makefile('r', encoding=self.encoding)
        self.welcome = self.getresp()
        return self.welcome

    def ntransfercmd(self, cmd, rest=None):
        # Resume the control session on data connections, which ftplib does not do itself.
        conn, size = ftplib.FTP.ntransfercmd(self, cmd, rest)
        if self._prot_p:
            conn = self.context.wrap_socket(conn, session=self.sock.session)
        return conn, size


context = ssl.create_default_context()
context.check_hostname = False
context.verify_mode = ssl.CERT_NONE

with ImplicitFTP(context=context) as ftp:
    assert ftp.connect('127.0.0.1', port, 10).startswith('220 ')
    try:
        ftp.sendcmd('AUTH TLS')
    except ftplib.error_perm as error:
        assert str(error).startswith('534 '), str(error)
    else:
        raise AssertionError('AUTH TLS must be rejected on an implicit connection')
    # FTP.login instead of FTP_TLS.login: the latter sends AUTH TLS by itself.
    ftplib.FTP.login(ftp)

    # Use TLS on data connections without sending PBSZ and PROT P, which a client may do in this
    # mode. It would fail if the server started with clear data connections.
    ftp._prot_p = True
    assert ftp.storbinary('STOR upload', io.BytesIO(content)).startswith('226 ')
    received = []
    assert ftp.retrbinary('RETR upload', received.append).startswith('226 ')
    assert b''.join(received) == content
    assert 'upload' in ftp.nlst()
    assert 'upload' in dict(ftp.mlsd())

    # The usual sequence and a switch to clear data connections work as in explicit mode.
    ftp.prot_p()
    assert 'upload' in ftp.nlst()
    ftp.prot_c()
    assert 'upload' in ftp.nlst()
    assert ftp.quit().startswith('221 ')
