"""Private pilot ingress and allowlisted HTTPS egress for the browser VM."""
import asyncio
import os

HOSTS = {"www.myopenmath.com", "myopenmath.com"}
HOSTS.update(os.environ.get("PILOT_PACKAGE_HOSTS", "").split())
VPS = os.environ["PILOT_VPS_IP"]
NAS = os.environ["PILOT_NAS_IP"]
VM = os.environ["PILOT_VM_IP"]
BRIDGE = os.environ["PILOT_BRIDGE_IP"]


async def relay(reader, writer, remote_reader, remote_writer):
    async def copy(source, destination):
        while chunk := await source.read(65536):
            destination.write(chunk)
            await destination.drain()

    tasks = [asyncio.create_task(copy(reader, remote_writer)),
             asyncio.create_task(copy(remote_reader, writer))]
    try:
        await asyncio.wait(tasks, return_when=asyncio.FIRST_COMPLETED)
    finally:
        for task in tasks:
            task.cancel()
        await asyncio.gather(*tasks, return_exceptions=True)
        remote_writer.close()


async def ingress(reader, writer):
    try:
        if writer.get_extra_info("peername")[0] == VPS:
            remote = await asyncio.wait_for(asyncio.open_connection(VM, 8793), 5)
            await relay(reader, writer, *remote)
    except (OSError, asyncio.TimeoutError):
        pass
    finally:
        writer.close()


async def egress(reader, writer):
    try:
        if writer.get_extra_info("peername")[0] != VM:
            return
        raw = await asyncio.wait_for(reader.readuntil(b"\r\n\r\n"), 5)
        parts = raw.split(b"\r\n", 1)[0].decode("ascii").split()
        if len(parts) != 3 or parts[0] != "CONNECT":
            return
        host, _, port = parts[1].lower().partition(":")
        if port != "443" or host not in HOSTS:
            writer.write(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n")
            await writer.drain()
            return
        remote = await asyncio.wait_for(asyncio.open_connection(host, 443), 8)
        writer.write(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        await writer.drain()
        await relay(reader, writer, *remote)
    except (OSError, UnicodeError, asyncio.TimeoutError, asyncio.IncompleteReadError, asyncio.LimitOverrunError):
        pass
    finally:
        writer.close()


async def main():
    incoming = await asyncio.start_server(ingress, NAS, 18944)
    outgoing = await asyncio.start_server(egress, BRIDGE, 18945, limit=8192)
    async with incoming, outgoing:
        await asyncio.gather(incoming.serve_forever(), outgoing.serve_forever())


if __name__ == "__main__":
    asyncio.run(main())
