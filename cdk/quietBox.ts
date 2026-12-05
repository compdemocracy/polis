import * as cdk from 'aws-cdk-lib';
import { aws_ec2 as ec2, aws_iam as iam, aws_s3 as s3 } from 'aws-cdk-lib';
import { checkBoxes } from './checkBox';
import { testBoxBudget } from './testBoxBudget';
import { Construct } from 'constructs';
import { readFileSync } from 'fs';
import { join } from 'path';

export class QuietBoxStack extends cdk.Stack {
  constructor(scope: Construct, id: string, props: cdk.StackProps) {
    super(scope, id, props);
    const vpc = new ec2.Vpc(this, 'Network', {
      ipAddresses: ec2.IpAddresses.cidr('10.87.0.0/24'), maxAzs: 1, natGateways: 0,
      createInternetGateway: false, restrictDefaultSecurityGroup: false,
      subnetConfiguration: [{ name: 'Timing', subnetType: ec2.SubnetType.PRIVATE_ISOLATED }],
    });
    const bucket = new s3.Bucket(this, 'Artifacts', {
      encryption: s3.BucketEncryption.S3_MANAGED, enforceSSL: true,
      blockPublicAccess: s3.BlockPublicAccess.BLOCK_ALL,
      lifecycleRules: [
        { prefix: 'inputs/', expiration: cdk.Duration.days(1), abortIncompleteMultipartUploadAfter: cdk.Duration.days(1) },
        { prefix: 'results/', expiration: cdk.Duration.days(7), abortIncompleteMultipartUploadAfter: cdk.Duration.days(1) },
        { prefix: 'admission/', expiration: cdk.Duration.days(62) },
      ],
    });
    cdk.Tags.of(this).add('Purpose', 'polis-quiet-timing');
    const endpoint = vpc.addGatewayEndpoint('PackagesAndArtifacts', { service: ec2.GatewayVpcEndpointAwsService.S3 });
    const role = new iam.Role(this, 'TimingRole', { assumedBy: new iam.ServicePrincipal('ec2.amazonaws.com') });
    for (const [action, prefix] of [['s3:GetObject', 'inputs/*'], ['s3:PutObject', 'results/*']]) {
      const resources = [bucket.arnForObjects(prefix)];
      role.addToPolicy(new iam.PolicyStatement({ actions: [action], resources }));
      endpoint.addToPolicy(new iam.PolicyStatement({ principals: [new iam.StarPrincipal()], actions: [action], resources,
        conditions: { ArnEquals: { 'aws:PrincipalArn': role.roleArn } } }));
    }
    endpoint.addToPolicy(new iam.PolicyStatement({
      principals: [new iam.StarPrincipal()], actions: ['s3:GetObject'],
      resources: [`arn:${this.partition}:s3:::al2023-repos-${this.region}-de612dc2/*`],
    }));
    const profile = new iam.CfnInstanceProfile(this, 'Profile', { roles: [role.roleName] });
    const sg = new ec2.SecurityGroup(this, 'TestTraffic', { vpc, allowAllOutbound: false });
    // The only external route in this subnet is the bucket-restricted S3 gateway.
    sg.addEgressRule(ec2.Peer.anyIpv4(), ec2.Port.tcp(443));
    const guest = readFileSync(join(__dirname, '../deploy/quiet-box/guest.sh'), 'utf8')
      .replace('@BUCKET@', bucket.bucketName);
    const template = new ec2.CfnLaunchTemplate(this, 'Template', {
      launchTemplateName: 'polis-quiet-box',
      launchTemplateData: {
        imageId: '{{resolve:ssm:/aws/service/ami-amazon-linux-latest/al2023-ami-kernel-default-arm64}}',
        instanceType: 'c7g.2xlarge', placement: { tenancy: 'default' },
        iamInstanceProfile: { arn: profile.attrArn },
        metadataOptions: { httpTokens: 'required', httpPutResponseHopLimit: 1 },
        instanceInitiatedShutdownBehavior: 'terminate', userData: cdk.Fn.base64(guest),
        networkInterfaces: [{ deviceIndex: 0, subnetId: vpc.isolatedSubnets[0].subnetId,
          // One primary address can belong to only one live timing host.
          privateIpAddress: '10.87.0.10', associatePublicIpAddress: false,
          deleteOnTermination: true, groups: [sg.securityGroupId] }],
        blockDeviceMappings: [{ deviceName: '/dev/xvda', ebs: { volumeType: 'gp3',
          volumeSize: 64, encrypted: true, deleteOnTermination: true } }],
        tagSpecifications: ['instance', 'volume'].map(resourceType => ({
          resourceType, tags: [{ key: 'Purpose', value: 'polis-quiet-timing' }],
        })),
      },
    });
    testBoxBudget(this, bucket, role, { ...checkBoxes(this, profile, bucket), Quiet: template.ref, QuietVersion: template.attrLatestVersionNumber,
      SUBNET: vpc.isolatedSubnets[0].subnetId });
    new cdk.CfnOutput(this, 'Subnet', { value: vpc.isolatedSubnets[0].subnetId });
    new cdk.CfnOutput(this, 'Bucket', { value: bucket.bucketName });
    new cdk.CfnOutput(this, 'TemplateId', { value: template.ref });
    new cdk.CfnOutput(this, 'TemplateVersion', { value: template.attrLatestVersionNumber });
  }
}
