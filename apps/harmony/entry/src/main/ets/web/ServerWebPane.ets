import { partitionBlock } from './PersistentPartition';

@Component
export struct ServerWebPane {
  @Prop serverId: string = '';
  @Prop profile: string = '';
  @Prop mountUrl: string = '';
  @Prop connected: boolean = false;

  build() {
    Column({ space: 8 }) {
      if (!this.connected) {
        Text('连接已断开').fontWeight(FontWeight.Medium)
        Text('未加载网页。').fontSize(14)
      } else {
        Text('此设备暂不能安全打开服务器网页').fontWeight(FontWeight.Medium)
        Text(partitionBlock(this.serverId, this.profile) === 'BLOCKED_INVALID_PARTITION_HANDLE' ?
          '分区标识无效。请重新打开服务器记录。' : '尚无经验证的独占持久分区，未加载网页。').fontSize(14)
      }
    }.width('100%').alignItems(HorizontalAlign.Start)
  }
}
