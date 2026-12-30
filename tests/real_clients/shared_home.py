"""A publisher and a read-only client keep the same directory open across a replacement."""
import ftplib
import io
import sys


def connect(user):
    ftp = ftplib.FTP()
    ftp.connect(sys.argv[1], int(sys.argv[2]), timeout=10)
    ftp.login(user, 'test')
    return ftp


def denied(action):
    try:
        action()
    except ftplib.error_perm as error:
        assert str(error).startswith('550 '), error
    else:
        raise AssertionError('restricted operation succeeded')


def check_visible(reader, expected):
    assert reader.size('payload') == len(expected)
    data = bytearray()
    reply = reader.retrbinary('RETR payload', data.extend)
    assert reply.startswith('226 '), reply
    assert data == expected, data


with connect('read') as reader, connect('write') as writer:
    # Publish only after both parts have arrived. An append must preserve the
    # prefix even though the writer has no permission to read the file.
    writer.storbinary('STOR pending', io.BytesIO(b'first\x00'))
    writer.storbinary('APPE pending', io.BytesIO(b'second\xff'))
    check_visible(reader, b'original')
    writer.rename('pending', 'payload')
    check_visible(reader, b'first\x00second\xff')

    # Replacing the directory entry must not change either session's rights.
    denied(lambda: reader.storbinary('APPE payload', io.BytesIO(b'unwanted')))
    denied(lambda: writer.retrbinary('RETR payload', lambda chunk: None))
    check_visible(reader, b'first\x00second\xff')
    writer.storbinary('APPE payload', io.BytesIO(b'!'))
    check_visible(reader, b'first\x00second\xff!')
    assert reader.nlst() == ['payload']
