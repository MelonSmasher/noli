"""Scripted peer response bytes/framing, never a client or forwarding adapter."""
import json
import socket
import time


def emit(sock,lane,index,script,attempt,errors,retain,save,stop):
    plan=script.get('transport',{})
    body=script['body']
    if plan.get('generated_text_bytes'):
        size=plan['generated_text_bytes']
        if size!=2*1024*1024: raise ValueError('only declared bounded backpressure text size supported')
        events=[]
        for frame in body.split(b'\n\n'):
            if not frame: continue
            event=json.loads(next(line[6:] for line in frame.splitlines() if line.startswith(b'data: ')))
            if event.get('type')=='content_block_delta' and event.get('delta',{}).get('type')=='text_delta': event['delta']['text']='x'*size
            events.append(('event: '+event['type']+'\ndata: '+json.dumps(event,separators=(',',':'))+'\n\n').encode())
        body=b''.join(events)
    actual=body
    truncate=plan.get('terminate_after_bytes')
    if truncate:
        if truncate!='before-terminal-message-delta': raise ValueError('unknown truncation semantic boundary')
        at=body.find(b'event: message_delta\n')
        if at<0 or b'event: content_block_stop\n' not in body[:at] or b'"text_delta"' not in body[:at]: raise ValueError('truncation lacks completed non-thinking text before terminal state')
        actual=body[:at]
        attempt['scripted_truncation']={'boundary':truncate,'full_body_bytes':len(body),'sent_body_bytes':len(actual)}
    chunked=plan.get('framing')=='chunked'
    close=bool(plan.get('close_after_response'))
    if plan.get('peer_socket_sndbuf'): sock.setsockopt(socket.SOL_SOCKET,socket.SO_SNDBUF,plan['peer_socket_sndbuf'])
    head=b'HTTP/1.1 '+str(script['status']).encode()+b' Synthetic\r\nContent-Type: '+(b'text/event-stream' if script['status']==200 else b'application/json')+b'\r\n'
    head+=(b'Transfer-Encoding: chunked\r\n' if chunked else b'Content-Length: '+str(len(body)+plan.get('declared_extra_bytes',0)).encode()+b'\r\n')
    head+=b'request-id: synthetic-request\r\nConnection: '+(b'close' if close else b'keep-alive')+b'\r\n'
    for k,v in script['headers']: head+=k.encode('ascii')+b': '+v.encode('latin1')+b'\r\n'
    head+=b'\r\n'
    retain(lane/f'response-{index}.planned.http',head+body,errors)
    retain(lane/f'response-{index}.planned.body',body,errors)
    step=plan.get('body_split') or script['split'] or max(len(actual),1)
    writes=[]; attempt['state']='response-started'
    def send(data):
        start=time.monotonic(); sock.sendall(data); end=time.monotonic()
        if plan.get('retain_write_timings'): writes.append({'bytes':len(data),'started_at':start,'finished_at':end,'duration_ms':(end-start)*1000})
    try:
        send(head)
        for offset in range(0,len(actual),step):
            part=actual[offset:offset+step]
            send(format(len(part),'x').encode()+b'\r\n'+part+b'\r\n' if chunked else part)
            if offset+len(part)<len(actual) and plan.get('inter_chunk_delay'):
                if stop.wait(plan['inter_chunk_delay']):
                    attempt.update(state='stopped-between-response-chunks',response_complete=False)
                    return True
        if chunked and not truncate: send(b'0\r\n\r\n')
        attempt.update(state='response-scripted-truncation' if truncate else 'response-complete',response_complete=not bool(truncate))
    finally:
        if plan.get('retain_write_timings'):
            save(lane/f'response-{index}.writes.json',{'socket_sndbuf':sock.getsockopt(socket.SOL_SOCKET,socket.SO_SNDBUF),'writes':writes,'boundary':'actual peer sendall timing; not proof native SDK stopped pulling the network'},errors)
    return close
