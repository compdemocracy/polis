import * as cdk from 'aws-cdk-lib';
import { aws_ec2 as ec2, aws_iam as iam, aws_s3 as s3 } from 'aws-cdk-lib';
import { CI_BOOTSTRAP_PINS } from './ciEc2';
import { readFileSync } from 'fs';
import { join } from 'path';

export function checkBoxes(stack: cdk.Stack, profile: iam.CfnInstanceProfile, bucket: s3.Bucket) {
  // Independent of the isolated timing subnet. Package downloads use a public
  // address for the lifetime of a check. No inbound rule or NAT gateway.
  const vpc = new ec2.Vpc(stack, 'CheckNetwork', {ipAddresses: ec2.IpAddresses.cidr('10.88.0.0/24'),
    maxAzs: 1, natGateways: 0, restrictDefaultSecurityGroup: false,
    subnetConfiguration: [{name: 'Checks', subnetType: ec2.SubnetType.PUBLIC}]});
  const sg = new ec2.SecurityGroup(stack, 'CheckTraffic', {vpc, allowAllOutbound: false});
  for (const port of [80, 443]) sg.addEgressRule(ec2.Peer.anyIpv4(), ec2.Port.tcp(port));
  const subnet = vpc.publicSubnets[0].subnetId;
  const result: Record<string, string> = {CHECK_SUBNET: subnet};
  const dir = join(__dirname, '../deploy/quiet-box');
  const guest = readFileSync(join(dir, 'check-guest.sh'), 'utf8').replace('@BUCKET@', bucket.bucketName)
    .replace('@COMPOSE_ARM@', CI_BOOTSTRAP_PINS.compose.aarch64).replace('@COMPOSE_X86@', CI_BOOTSTRAP_PINS.compose.x86_64)
    .replace('@COMPOSE_VERSION@', CI_BOOTSTRAP_PINS.compose.version).replace('@UV_URL@', CI_BOOTSTRAP_PINS.uv.url)
    .replace('@UV_SUM@', CI_BOOTSTRAP_PINS.uv.sha256);
  for (const lane of ['Arm', 'X86']) {
    const arch = lane === 'Arm' ? 'arm64' : 'x86_64';
    const image = new cdk.CfnParameter(stack, lane + 'CheckImage', {type: 'AWS::SSM::Parameter::Value<AWS::EC2::Image::Id>',
      description: 'Parameter containing a regional AL2023 runner AMI for ' + arch,
      default: '/aws/service/ami-amazon-linux-latest/al2023-ami-kernel-default-' + arch});
    const template = new ec2.CfnLaunchTemplate(stack, lane + 'Checks', {launchTemplateData: {
      imageId: image.valueAsString, instanceType: lane === 'Arm' ? 'c7g.large' : 'c7i.large',
      iamInstanceProfile: {arn: profile.attrArn}, metadataOptions: {httpTokens: 'required', httpPutResponseHopLimit: 1},
      instanceInitiatedShutdownBehavior: 'terminate', userData: cdk.Fn.base64(guest),
      networkInterfaces: [{deviceIndex: 0, subnetId: subnet, associatePublicIpAddress: true, deleteOnTermination: true,
        groups: [sg.securityGroupId]}], blockDeviceMappings: [{deviceName: '/dev/xvda',
        ebs: {volumeType: 'gp3', volumeSize: 128, encrypted: true, deleteOnTermination: true}}],
      tagSpecifications: ['instance', 'volume'].map(resourceType => ({resourceType,
        tags: [{key: 'Purpose', value: 'polis-quiet-timing'}]})),
    }});
    result[lane] = template.ref;
    result[lane + 'Version'] = template.attrLatestVersionNumber;
  }
  return result;
}
